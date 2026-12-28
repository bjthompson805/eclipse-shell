//! Agent quota and local token usage for the bar and popout.

mod providers;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gtk::{gio, glib};
use gtk4 as gtk;
use serde::{Deserialize, Serialize};

use crate::config::state_dir;

const POLL: Duration = Duration::from_secs(120);
const ENDPOINT: &str = "https://api.anthropic.com/api/oauth/usage";
/// macOS's keychain tool, in Eclipse FreeBSD's Darling root.
const SECURITY: &str = "/compat/darling/usr/bin/security";
const SCAN_DAYS: u64 = 8;

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct Limit {
    pub percent: u32,
    /// Unix seconds, when known.
    pub resets_at: Option<i64>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub session: Option<Limit>,
    pub weekly: Option<Limit>,
    /// "Pro", "Max 20X", ...
    pub plan: String,
    /// Unix seconds of the last good reading, and of the last attempt.
    pub updated_at: Option<i64>,
    pub checked_at: Option<i64>,
    /// Why the last check gave nothing, if it didn't.
    pub problem: Option<String>,
    #[serde(skip)]
    pub refreshing: bool,
    partner: WindowsPair,
    /// Tokens per local day ("2026-11-11"), oldest first.
    pub days: Vec<(String, u64)>,
    /// Tokens per model, largest first.
    pub models: Vec<(String, u64)>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Claude,
    Codex,
    Antigravity,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pool {
    #[default]
    Gemini,
    ClaudeGpt,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Selection {
    provider: Provider,
    pool: Pool,
}

#[derive(Default, Serialize, Deserialize)]
struct Readings {
    claude: Usage,
    codex: Usage,
    antigravity: Usage,
}

impl Readings {
    fn get_mut(&mut self, provider: Provider) -> &mut Usage {
        match provider {
            Provider::Claude => &mut self.claude,
            Provider::Codex => &mut self.codex,
            Provider::Antigravity => &mut self.antigravity,
        }
    }
}

thread_local! {
    static SELECTION: Cell<Selection> = Cell::new(load_state("agent-usage-selection.json"));
    static READINGS: RefCell<Readings> = RefCell::new(load_state("agent-usage-cache.json"));
    static LISTENERS: RefCell<Vec<Box<dyn Fn()>>> = RefCell::default();
    static WAKE: RefCell<Option<async_channel::Sender<bool>>> = RefCell::default();
}

fn load_state<T: serde::de::DeserializeOwned + Default>(file: &str) -> T {
    std::fs::read(state_dir().join(file)).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default()
}

fn save_state(file: &str, value: &impl Serialize) {
    let dir = state_dir();
    let path = dir.join(file);
    if let Err(error) = std::fs::create_dir_all(&dir).and_then(|_| {
        glib::file_set_contents(&path, &serde_json::to_vec(value)?).map_err(std::io::Error::other)
    }) {
        eprintln!("Could not save agent usage state: {error}");
    }
}

pub fn provider() -> Provider {
    SELECTION.with(|s| s.get().provider)
}

pub fn pool() -> Pool {
    SELECTION.with(|s| s.get().pool)
}

pub fn select_provider(provider: Provider) {
    SELECTION.with(|s| {
        let selection = Selection { provider, ..s.get() };
        s.set(selection);
        save_state("agent-usage-selection.json", &selection);
    });
    notify();
    wake(false);
}

pub fn select_pool(pool: Pool) {
    SELECTION.with(|s| {
        let selection = Selection { pool, ..s.get() };
        s.set(selection);
        save_state("agent-usage-selection.json", &selection);
    });
    notify();
}

pub fn current() -> Usage {
    READINGS.with(|r| {
        let mut usage = r.borrow_mut().get_mut(provider()).clone();
        if provider() == Provider::Antigravity && pool() == Pool::ClaudeGpt {
            (usage.session, usage.weekly) = usage.partner;
        }
        usage
    })
}

pub fn on_change(f: impl Fn() + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

fn notify() {
    LISTENERS.with(|l| l.borrow().iter().for_each(|f| f()));
}

fn update(provider: Provider, f: impl FnOnce(&mut Usage)) {
    READINGS.with(|r| f(r.borrow_mut().get_mut(provider)));
    if provider == self::provider() {
        notify();
    }
}

fn wake(force: bool) {
    WAKE.with(|w| {
        if let Some(wake) = w.borrow().as_ref() {
            let _ = wake.try_send(force);
        }
    });
}

pub fn refresh_now() {
    wake(true);
}

type WindowsPair = (Option<Limit>, Option<Limit>);
type TokenStats = (Vec<(String, u64)>, Vec<(String, u64)>);

#[derive(Default)]
struct Quota {
    limits: WindowsPair,
    partner: WindowsPair,
    plan: String,
}

pub fn start() {
    let (wake, woken) = async_channel::unbounded::<bool>();
    WAKE.with(|w| *w.borrow_mut() = Some(wake));
    glib::spawn_future_local(async move {
        let mut attempts = [None; 3];
        let mut scans = [None; 3];
        let mut force = false;
        loop {
            let selected = provider();
            let index = selected as usize;
            let interval = if force { Duration::from_secs(5) } else { POLL };
            if attempts[index].is_none_or(|last: std::time::Instant| last.elapsed() >= interval) {
                attempts[index] = Some(std::time::Instant::now());
                update(selected, |u| u.refreshing = true);
                let result = match selected {
                    Provider::Claude => fetch_limits().await.map(|(session, weekly, plan)| Quota { limits: (session, weekly), plan, ..Quota::default() }),
                    Provider::Codex => providers::codex_limits().await,
                    Provider::Antigravity => providers::antigravity_limits().await,
                };
                let scan_interval = if selected == Provider::Claude { POLL } else { Duration::from_secs(900) };
                let stats = if force || scans[index].is_none_or(|last: std::time::Instant| last.elapsed() >= scan_interval) {
                    scans[index] = Some(std::time::Instant::now());
                    gio::spawn_blocking(move || match selected {
                        Provider::Claude => scan_transcripts(),
                        _ => providers::scan_transcripts(selected),
                    }).await.ok()
                } else {
                    None
                };
                let now = glib::real_time() / 1_000_000;
                update(selected, |u| {
                    u.refreshing = false;
                    u.checked_at = Some(now);
                    if let Some((days, models)) = stats {
                        u.days = days;
                        u.models = models;
                    }
                    match result {
                        Ok(quota) => {
                            u.session = quota.limits.0.or(u.session);
                            u.weekly = quota.limits.1.or(u.weekly);
                            u.partner.0 = quota.partner.0.or(u.partner.0);
                            u.partner.1 = quota.partner.1.or(u.partner.1);
                            u.plan = quota.plan;
                            u.updated_at = Some(now);
                            u.problem = None;
                        }
                        Err(problem) => u.problem = Some(problem),
                    }
                });
                READINGS.with(|r| save_state("agent-usage-cache.json", &*r.borrow()));
            }
            if selected != provider() {
                continue;
            }
            let remaining = POLL.saturating_sub(attempts[index].unwrap().elapsed());
            force = false;
            crate::bar::first_of(glib::timeout_future(remaining), async {
                force = woken.recv().await.unwrap_or(false);
                while let Ok(request) = woken.try_recv() {
                    force |= request;
                }
            }).await;
        }
    });
}

#[derive(Deserialize)]
struct Credentials {
    #[serde(rename = "claudeAiOauth")]
    oauth: Option<OAuth>,
}

#[derive(Deserialize)]
struct OAuth {
    #[serde(rename = "accessToken")]
    access_token: String,
    #[serde(rename = "subscriptionType", default)]
    subscription: String,
    #[serde(rename = "rateLimitTier", default)]
    tier: String,
}

#[derive(Deserialize)]
struct Windows {
    five_hour: Option<Window>,
    seven_day: Option<Window>,
    seven_day_oauth_apps: Option<Window>,
}

#[derive(Deserialize)]
struct Window {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

fn claude_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| glib::home_dir().join(".claude"))
}

/// "max_20x" tiers read as "Max 20X"; otherwise the subscription, capitalised.
fn plan_label(oauth: &OAuth) -> String {
    if let Some(multiple) = oauth.tier.to_lowercase().split("max_").nth(1).and_then(|r| r.split('_').next()).filter(|m| m.ends_with('x')) {
        return format!("Max {}", multiple.to_uppercase());
    }
    let mut chars = oauth.subscription.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// What the macOS Claude Code, run through Darling, keeps in the login
/// keychain in place of `.credentials.json`.
async fn keychain_credentials() -> Option<String> {
    // With its own config directory, Claude Code names the entry
    // differently; the plain name could be another account's.
    if std::env::var_os("CLAUDE_CONFIG_DIR").is_some() {
        return None;
    }
    let user = glib::user_name();
    let args = [SECURITY, "find-generic-password", "-a"].map(std::ffi::OsStr::new);
    let rest = ["-s", "Claude Code-credentials", "-w"].map(std::ffi::OsStr::new);
    let argv: Vec<_> = args.into_iter().chain([user.as_os_str()]).chain(rest).collect();
    // Fails at once where Darling isn't installed.
    let process = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE).ok()?;
    // A locked keychain may wait for a password nobody is asked for.
    let Ok(result) = glib::future_with_timeout(Duration::from_secs(5), process.communicate_utf8_future(None)).await else {
        process.force_exit();
        return None;
    };
    let (stdout, _) = result.ok()?;
    stdout.filter(|_| process.is_successful()).map(String::from)
}

async fn claude_oauth() -> Option<OAuth> {
    let parse = |raw: String| serde_json::from_str::<Credentials>(&raw).ok()?.oauth;
    // The keychain first, as Claude Code does: a `.credentials.json` beside
    // it is left from another build.
    if let Some(oauth) = keychain_credentials().await.and_then(parse) {
        return Some(oauth);
    }
    std::fs::read_to_string(claude_dir().join(".credentials.json")).ok().and_then(parse)
}

async fn fetch_limits() -> Result<(Option<Limit>, Option<Limit>, String), String> {
    let oauth = claude_oauth().await.ok_or("Sign in to Claude Code to see its limits.")?;
    // A curl config file on stdin carries the headers.
    let config = format!(
        "header = \"Authorization: Bearer {}\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\nheader = \"Accept: application/json\"\n",
        oauth.access_token
    );
    let process = gio::Subprocess::newv(
        &["curl", "-s", "--max-time", "8", "-w", "\n%{http_code}", "-K", "-", ENDPOINT].map(std::ffi::OsStr::new),
        gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    )
    .map_err(|e| e.to_string())?;
    let (stdout, _) = process.communicate_utf8_future(Some(config)).await.map_err(|e| e.to_string())?;
    let stdout = stdout.map(String::from).unwrap_or_default();
    // curl prints an error status's body like any other, so the status
    // rides on its own last line.
    let (body, status) = stdout.rsplit_once('\n').unwrap_or(("", ""));
    match status.trim().parse::<u32>().unwrap_or(0) {
        200..=299 => {}
        429 => return Err("The usage endpoint is rate-limiting checks. Retrying shortly.".into()),
        0 => return Err("Couldn't reach the usage endpoint.".into()),
        code => return Err(format!("The usage endpoint answered with status {code}.")),
    }
    let windows: Windows = serde_json::from_str(body).map_err(|_| "The usage endpoint sent something unexpected.".to_owned())?;
    let weekly = windows.seven_day_oauth_apps.or(windows.seven_day);
    // The endpoint has reported both fractions and percentages; any value
    // of 1 or more means percentages.
    let values = [windows.five_hour.as_ref(), weekly.as_ref()].map(|w| w.and_then(|w| w.utilization));
    let percentages = values.iter().flatten().any(|v| *v >= 1.0);
    let limit = |w: Option<Window>| {
        let w = w?;
        let u = w.utilization?;
        let percent = if percentages { u } else { u * 100.0 };
        let resets_at = w.resets_at.and_then(|r| glib::DateTime::from_iso8601(&r, None).ok()).map(|d| d.to_unix());
        Some(Limit { percent: percent.round().clamp(0.0, 100.0) as u32, resets_at })
    };
    let (session, weekly) = (limit(windows.five_hour), limit(weekly));
    if session.is_none() && weekly.is_none() {
        return Err("The usage endpoint returned no limits.".into());
    }
    Ok((session, weekly, plan_label(&oauth)))
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    timestamp: String,
    #[serde(rename = "requestId", default)]
    request_id: String,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    role: Option<String>,
    model: Option<String>,
    usage: Option<Tokens>,
}

#[derive(Deserialize)]
struct Tokens {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
}

/// Tokens by local day (oldest first, the last seven) and by model
/// (largest first). Runs on a worker thread.
fn scan_transcripts() -> (Vec<(String, u64)>, Vec<(String, u64)>) {
    let cutoff = SystemTime::now() - Duration::from_secs(SCAN_DAYS * 86_400);
    let mut files = Vec::new();
    collect_transcripts(&claude_dir().join("projects"), cutoff, &mut files);

    let mut seen = HashSet::new();
    let mut days: BTreeMap<String, u64> = BTreeMap::new();
    let mut models: HashMap<String, u64> = HashMap::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        for line in text.lines().filter(|l| l.contains("\"usage\"")) {
            let Ok(line) = serde_json::from_str::<Line>(line) else { continue };
            let Some(message) = line.message else { continue };
            if line.kind != "assistant" && message.role.as_deref() != Some("assistant") {
                continue;
            }
            let Some(t) = message.usage else { continue };
            let tokens = t.input_tokens + t.output_tokens + t.cache_read_input_tokens + t.cache_creation_input_tokens;
            // A message is written once per content block; count it once.
            let id = message.id.unwrap_or(line.request_id);
            if tokens == 0 || (!id.is_empty() && !seen.insert(id)) {
                continue;
            }
            let Some(day) = local_day(&line.timestamp) else { continue };
            *days.entry(day).or_default() += tokens;
            *models.entry(message.model.unwrap_or_else(|| "claude".into())).or_default() += tokens;
        }
    }
    let days: Vec<_> = days.into_iter().collect();
    let days = days[days.len().saturating_sub(7)..].to_vec();
    let mut models: Vec<_> = models.into_iter().filter(|(m, _)| m != "<synthetic>").collect();
    models.sort_by(|a, b| b.1.cmp(&a.1));
    (days, models)
}

fn collect_transcripts(dir: &Path, cutoff: SystemTime, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect_transcripts(&path, cutoff, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") && meta.modified().is_ok_and(|m| m >= cutoff) {
            out.push(path);
        }
    }
}

/// The local calendar day of an ISO 8601 timestamp.
fn local_day(timestamp: &str) -> Option<String> {
    let utc = glib::DateTime::from_iso8601(timestamp, None).ok()?;
    Some(utc.to_local().ok()?.format("%Y-%m-%d").ok()?.to_string())
}

/// "1.2M", "34.5K", "812".
pub fn format_tokens(n: u64) -> String {
    let n = n as f64;
    match n {
        n if n >= 1e9 => format!("{:.1}B", n / 1e9),
        n if n >= 1e6 => format!("{:.1}M", n / 1e6),
        n if n >= 1e3 => format!("{:.1}K", n / 1e3),
        n => format!("{n}"),
    }
}
