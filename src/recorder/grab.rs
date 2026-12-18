//! A monitor's frames, through ext-image-copy-capture (the protocol grim
//! uses). Not wlr-screencopy: Hyprland fails every wlr-screencopy frame on a
//! monitor whose buffer format it never settled, as on Apple GPUs, and this
//! protocol doesn't care.
//!
//! One session on one output, one shared-memory buffer the compositor copies
//! each frame into, with the cursor painted in. [`Grab::next`] waits for the
//! next frame, which the compositor sends once something on screen changed.

use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::time::Duration;

use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::{ext_image_capture_source_v1::ExtImageCaptureSourceV1 as Source, ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1 as SourceManager};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self as frame_v1, ExtImageCopyCaptureFrameV1 as Frame},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1 as Manager, Options},
    ext_image_copy_capture_session_v1::{self as session_v1, ExtImageCopyCaptureSessionV1 as Session},
};

#[derive(Default)]
struct State {
    shm: Option<wl_shm::WlShm>,
    source_manager: Option<SourceManager>,
    manager: Option<Manager>,
    /// Every output, with its name once it's known.
    outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    size: Option<(u32, u32)>,
    formats: Vec<wl_shm::Format>,
    /// The session has sent its constraints.
    constraints: bool,
    stopped: bool,
    frame: FrameState,
}

#[derive(Default, PartialEq)]
enum FrameState {
    #[default]
    Idle,
    Waiting,
    Ready,
    Failed,
}

pub struct Grab {
    queue: EventQueue<State>,
    state: State,
    session: Session,
    _source: Source,
    buffer: wl_buffer::WlBuffer,
    _pool: wl_shm_pool::WlShmPool,
    _file: File,
    map: *mut libc::c_void,
    len: usize,
    pub width: u32,
    pub height: u32,
    /// ffmpeg's name for the pixel layout: bgr0 or rgb0.
    pub pix_fmt: &'static str,
}

impl Grab {
    /// A session on the output named `output` (the first one when it isn't
    /// found).
    pub fn open(output: &str) -> Result<Self, String> {
        let connection = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
        let mut queue: EventQueue<State> = connection.new_event_queue();
        let qh = queue.handle();
        connection.display().get_registry(&qh, ());
        let mut state = State::default();
        // Globals, then the outputs' names.
        for _ in 0..2 {
            queue.roundtrip(&mut state).map_err(|e| e.to_string())?;
        }
        let (Some(shm), Some(source_manager), Some(manager)) = (state.shm.clone(), state.source_manager.clone(), state.manager.clone()) else {
            return Err("the compositor doesn't offer ext-image-copy-capture".into());
        };
        let wl_output = state.outputs.iter().find(|(_, n)| n.as_deref() == Some(output)).or(state.outputs.first()).map(|(o, _)| o.clone()).ok_or("no outputs")?;
        let source = source_manager.create_source(&wl_output, &qh, ());
        let session = manager.create_session(&source, Options::PaintCursors, &qh, ());
        while !state.constraints && !state.stopped {
            queue.blocking_dispatch(&mut state).map_err(|e| e.to_string())?;
        }
        let (width, height) = state.size.filter(|_| !state.stopped).ok_or("the compositor won't capture this output")?;
        let (format, pix_fmt) = if state.formats.contains(&wl_shm::Format::Xrgb8888) {
            (wl_shm::Format::Xrgb8888, "bgr0")
        } else if state.formats.contains(&wl_shm::Format::Argb8888) {
            (wl_shm::Format::Argb8888, "bgr0")
        } else if state.formats.contains(&wl_shm::Format::Xbgr8888) {
            (wl_shm::Format::Xbgr8888, "rgb0")
        } else if state.formats.contains(&wl_shm::Format::Abgr8888) {
            (wl_shm::Format::Abgr8888, "rgb0")
        } else {
            return Err(format!("no 8-bit RGB shm format among {:?}", state.formats));
        };

        let len = width as usize * height as usize * 4;
        // SAFETY: memfd_create returns a fresh descriptor (or -1) that the
        // File then owns and closes.
        let fd = unsafe { libc::memfd_create(c"eclipse-shell-recording".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(len as u64).map_err(|e| e.to_string())?;
        // SAFETY: a shared read-only view of the whole file, unmapped on drop.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let pool = shm.create_pool(file.as_fd(), len as i32, &qh, ());
        let buffer = pool.create_buffer(0, width as i32, height as i32, width as i32 * 4, format, &qh, ());
        Ok(Self { queue, state, session, _source: source, buffer, _pool: pool, _file: file, map, len, width, height, pix_fmt })
    }

    /// Asks for the next frame and waits up to `timeout` for it. Some(pixels),
    /// rows of `width * 4` bytes, when it came; None when the wait ran out,
    /// and the frame is still coming: call again to keep waiting.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<&[u8]>, String> {
        if self.state.frame == FrameState::Idle {
            let frame = self.session.create_frame(&self.queue.handle(), ());
            frame.attach_buffer(&self.buffer);
            frame.damage_buffer(0, 0, self.width as i32, self.height as i32);
            frame.capture();
            self.state.frame = FrameState::Waiting;
        }
        self.dispatch(timeout)?;
        if self.state.stopped {
            return Err("the compositor stopped the capture (the monitor went away?)".into());
        }
        match self.state.frame {
            FrameState::Ready => {
                self.state.frame = FrameState::Idle;
                // SAFETY: the mapping lives as long as self, and the
                // compositor writes it only during a capture, which the
                // borrow on self keeps from starting.
                Ok(Some(unsafe { std::slice::from_raw_parts(self.map.cast::<u8>(), self.len) }))
            }
            FrameState::Failed => {
                self.state.frame = FrameState::Idle;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// The last frame again, as it sits in the buffer.
    pub fn last(&self) -> &[u8] {
        // SAFETY: as in next().
        unsafe { std::slice::from_raw_parts(self.map.cast::<u8>(), self.len) }
    }

    /// Reads and handles events, waiting up to `timeout` for some to come.
    fn dispatch(&mut self, timeout: Duration) -> Result<(), String> {
        self.queue.flush().map_err(|e| e.to_string())?;
        if self.queue.dispatch_pending(&mut self.state).map_err(|e| e.to_string())? > 0 {
            return Ok(());
        }
        if let Some(guard) = self.queue.prepare_read() {
            let mut fd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            let ready = unsafe { libc::poll(&mut fd, 1, timeout.as_millis().min(i32::MAX as u128) as i32) };
            if ready > 0 {
                match guard.read() {
                    Ok(_) => {}
                    Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        self.queue.dispatch_pending(&mut self.state).map_err(|e| e.to_string())?;
        Ok(())
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        // SAFETY: the mapping made in open(), unmapped once.
        unsafe { libc::munmap(self.map, self.len) };
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(state: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_output" if version >= 4 => state.outputs.push((registry.bind(name, 4, qh, ()), None)),
                "ext_output_image_capture_source_manager_v1" => state.source_manager = Some(registry.bind(name, 1, qh, ())),
                "ext_image_copy_capture_manager_v1" => state.manager = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(state: &mut Self, output: &wl_output::WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = state.outputs.iter_mut().find(|(o, _)| o == output)
        {
            entry.1 = Some(name);
        }
    }
}

impl Dispatch<Session, ()> for State {
    fn event(state: &mut Self, _: &Session, event: session_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            session_v1::Event::BufferSize { width, height } => {
                // A new size mid-recording (a mode change) would need a new
                // buffer and a new video; end the recording instead.
                if state.constraints && state.size != Some((width, height)) {
                    state.stopped = true;
                }
                state.size = Some((width, height));
            }
            session_v1::Event::ShmFormat { format: WEnum::Value(f) } => state.formats.push(f),
            session_v1::Event::Done => state.constraints = true,
            session_v1::Event::Stopped => state.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<Frame, ()> for State {
    fn event(state: &mut Self, frame: &Frame, event: frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            frame_v1::Event::Ready { .. } => {
                state.frame = FrameState::Ready;
                frame.destroy();
            }
            frame_v1::Event::Failed { reason } => {
                if reason == WEnum::Value(frame_v1::FailureReason::Stopped) {
                    state.stopped = true;
                }
                state.frame = FrameState::Failed;
                frame.destroy();
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(State: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(State: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(State: ignore SourceManager);
wayland_client::delegate_noop!(State: ignore Source);
wayland_client::delegate_noop!(State: ignore Manager);
