//! Slack Block Kit messages for factory alerts (docs/alerts.md, "Slack message contract").
//!
//! Every alert key maps to a plain-English title, a one-sentence impact, a short next
//! step, at most six fields and at most three link buttons. Summaries stay the API and
//! state contract, so fields are parsed out of them here; an alert saved by an older
//! binary renders the same way.
use crate::types::AlertSeverity;
use serde_json::{Value, json};

pub const DASHBOARD_URL: &str = "https://factory-gpu.bearded-pompano.ts.net";
pub const PIKVM_URL: &str = "https://factory-kvm.bearded-pompano.ts.net";
pub const FALLBACK_STATUS_URL: &str = "https://factory-ci-fallback.metacomet.workers.dev/status";
pub const ORG_URL: &str = "https://github.com/Metacomet-Technologies";
pub const REPO_URL: &str = "https://github.com/Metacomet-Technologies/factory";
pub const RUNNERS_URL: &str =
    "https://github.com/organizations/Metacomet-Technologies/settings/actions/runners";
pub const MAX_FIELDS: usize = 6;
pub const MAX_BUTTONS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Critical,
    Warning,
    Resolved,
    /// Info and test messages: the logo's brand blue, which is never a status color.
    Neutral,
}
impl Style {
    pub fn of(severity: AlertSeverity) -> Self {
        match severity {
            AlertSeverity::Critical => Self::Critical,
            AlertSeverity::Warning => Self::Warning,
            AlertSeverity::Info => Self::Neutral,
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Self::Critical => ":rotating_light:",
            Self::Warning => ":warning:",
            Self::Resolved => ":white_check_mark:",
            Self::Neutral => ":information_source:",
        }
    }
    fn color(self) -> &'static str {
        match self {
            Self::Critical => "#ff6a4f",
            Self::Warning => "#ffd447",
            Self::Resolved => "#7ee081",
            Self::Neutral => "#3154d5",
        }
    }
}

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A Slack date in Unix seconds, with an explicit UTC fallback.
pub fn slack_date(at_ms: i64) -> String {
    let utc = chrono::DateTime::from_timestamp_millis(at_ms)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "unknown UTC time".into());
    format!(
        "<!date^{}^{{date_short_pretty}} {{time}}|{utc}>",
        at_ms.div_euclid(1000)
    )
}

#[derive(Clone, Debug)]
pub struct Message {
    pub title: String,
    /// One sentence: what this means for the factory.
    pub impact: String,
    /// One short line: what to do about it.
    pub next: Option<String>,
    /// (label, value already escaped for mrkdwn).
    fields: Vec<(String, String)>,
    /// (label, URL), most specific first.
    buttons: Vec<(String, String)>,
}

impl Message {
    pub fn new(title: impl Into<String>, impact: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            impact: impact.into(),
            next: None,
            fields: vec![],
            buttons: vec![],
        }
    }
    fn next(mut self, next: impl Into<String>) -> Self {
        self.next = Some(next.into());
        self
    }
    pub fn field(&mut self, label: &str, value: impl AsRef<str>) {
        let value = value.as_ref().trim();
        if !value.is_empty() {
            self.fields.push((label.into(), escape(value)));
        }
    }
    /// A Slack date field; the date token is mrkdwn, so it is not escaped.
    pub fn date_field(&mut self, label: &str, at_ms: i64) {
        self.fields.push((label.into(), slack_date(at_ms)));
    }
    /// Puts a field first (such as "Since"), ahead of the parsed facts.
    pub fn first_date_field(&mut self, label: &str, at_ms: i64) {
        self.fields.insert(0, (label.into(), slack_date(at_ms)));
    }
    pub fn button(&mut self, label: &str, url: impl Into<String>) {
        let url = url.into();
        if !self.buttons.iter().any(|(_, u)| *u == url) {
            self.buttons.push((label.into(), url));
        }
    }
    /// Buttons that know the exact run, job or commit go ahead of page buttons.
    pub fn lead_buttons(&mut self, links: &[(String, String)]) {
        let rest = std::mem::take(&mut self.buttons);
        for (label, url) in links.iter().chain(rest.iter()) {
            self.button(label, url.clone());
        }
    }
    fn page(&mut self, label: &str, path: &str) {
        self.button(label, format!("{DASHBOARD_URL}{path}"));
    }

    /// The resolved parent: same facts and buttons, with the outcome in place of the
    /// impact and no next step.
    pub fn resolved(mut self, elapsed: &str, confirmed: bool) -> Self {
        let prefix = if confirmed { "Confirmed" } else { "Resolved" };
        self.title = format!("{prefix}: {}", self.title);
        self.impact = if confirmed {
            "Confirmed; nothing else to do.".into()
        } else {
            format!("Back to normal after {elapsed}.")
        };
        self.next = None;
        self
    }
    /// The threaded recovery reply: the duration first, then recovery-only facts.
    pub fn recovery(parent: &Message, elapsed: &str) -> Self {
        let mut reply = Message::new(
            format!("Back to normal after {elapsed}"),
            format!("Cleared: {}.", parent.title),
        );
        reply.buttons = parent.buttons.clone();
        reply
    }

    pub fn payload(
        &self,
        channel: &str,
        node: &str,
        key: &str,
        at: i64,
        style: Style,
        suffix: Option<&str>,
    ) -> Value {
        let title = escape(&self.title);
        let impact = escape(&self.impact);
        let mut text = format!("{} {title}", style.icon());
        if !impact.is_empty() {
            text.push_str(&format!(". {impact}"));
        }
        let mut lead = format!("*{title}*");
        if !impact.is_empty() {
            lead.push_str(&format!("\n{impact}"));
        }
        if let Some(next) = &self.next {
            lead.push_str(&format!("\n*Next:* {}", escape(next)));
        }
        let mut blocks =
            vec![json!({"type":"section","text":{"type":"mrkdwn","verbatim":true,"text":lead}})];
        if !self.fields.is_empty() {
            blocks.push(json!({"type":"section","fields":self.fields.iter().take(MAX_FIELDS).map(|(label, value)| json!({"type":"mrkdwn","verbatim":true,"text":format!("*{}*\n{value}", escape(label))})).collect::<Vec<_>>()}));
        }
        if !self.buttons.is_empty() {
            blocks.push(json!({"type":"actions","elements":self.buttons.iter().take(MAX_BUTTONS).enumerate().map(|(index, (label, url))| json!({"type":"button","action_id":format!("open_{index}"),"text":{"type":"plain_text","text":label,"emoji":true},"url":url})).collect::<Vec<_>>()}));
        }
        let mut context = format!("{} · {} · {}", escape(node), escape(key), slack_date(at));
        if let Some(suffix) = suffix {
            context.push_str(&format!(" · {}", escape(suffix)));
        }
        blocks.push(
            json!({"type":"context","elements":[{"type":"mrkdwn","verbatim":true,"text":context}]}),
        );
        json!({
            "channel": channel,
            "text": text,
            "unfurl_links": false,
            "unfurl_media": false,
            "attachments": [{"color": style.color(), "blocks": blocks}],
        })
    }
}

/// People's names for the machines.
pub fn machine(node: &str) -> String {
    match node {
        "factory-gpu" => "GPU server".into(),
        "factory-console" => "console".into(),
        "factory-mac" => "Mac mini".into(),
        "factory-kvm" => "PiKVM".into(),
        "black-mac" => "black Mac".into(),
        other => other.into(),
    }
}
/// A machine's name at the start of a title: "GPU server", "Mac mini", or a hostname as is.
fn machine_title(node: &str) -> String {
    let name = machine(node);
    if name == node {
        name
    } else {
        capitalized(&name)
    }
}
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

const FACTORY_KVM: &str = "factory-kvm";
const FACTORY_MAC: &str = "factory-mac";
const PLATFORM: [&str; 6] = [
    "battery:health_drop",
    "t2:drivers",
    "cooling:fan_stopped",
    "kernel:oom",
    "systemd:failed:",
    "kiosk:liveness",
];

/// (device, rest) for a `devices:<device>:…` key of a remote device; factory-gpu's own
/// device keys (`devices:fs:…`, `devices:fan:…`) return None.
fn remote_device(key: &str) -> Option<(&str, &str)> {
    let rest = key.strip_prefix("devices:")?;
    let (device, rest) = rest.split_once(':')?;
    device.starts_with("factory-").then_some((device, rest))
}

/// (device id, suffix) of a console platform alert key (docs/alerts.md, "factory-console
/// platform alerts"). Each key is `devices:{device_id}:{suffix}`.
pub fn platform_alert(key: &str) -> Option<(&str, &str)> {
    remote_device(key).filter(|(_, rest)| PLATFORM.iter().any(|p| rest.starts_with(p)))
}

/// The machine an alert is about, shown in the context line.
pub fn node_of(key: &str) -> &str {
    if let Some(node) = key.strip_prefix("node:") {
        return node;
    }
    if let Some((node, _)) = key.strip_prefix("service:").and_then(|s| s.split_once('/')) {
        return node;
    }
    if let Some((device, _)) = remote_device(key) {
        return device;
    }
    if key == "ci:mac_offline" {
        return FACTORY_MAC;
    }
    "factory-gpu"
}

/// The open alert whose message covers `key`, so `key` is not posted on its own while
/// that parent is open. `open` says whether a key is open.
pub fn parent_of(key: &str, open: impl Fn(&str) -> bool) -> Option<String> {
    let candidates: Vec<String> =
        if let Some((node, _)) = key.strip_prefix("service:").and_then(|s| s.split_once('/')) {
            vec![format!("node:{node}")]
        } else if let Some((device, _)) = remote_device(key) {
            vec![format!("node:{device}")]
        } else {
            match key {
                "meter:sync" | "retention:meter" => vec!["service:factory-gpu/meter-http".into()],
                "network:speedtest_failing" | "network:throughput_low" | "ci:fallback_check" => {
                    ["network:wan_down", "network:lan_down", "network:dns_down"]
                        .map(String::from)
                        .to_vec()
                }
                "ci:linux_slots" => vec!["ci:fallback_active".into()],
                "ci:mac_offline" => vec![format!("node:{FACTORY_MAC}")],
                _ => vec![],
            }
        };
    candidates.into_iter().find(|parent| open(parent))
}

/// How long the condition held before the alert opened, so "Since" shows when it began.
pub fn debounce_ms(key: &str) -> i64 {
    const MIN: i64 = 60_000;
    match key {
        _ if key.starts_with("node:") => 5 * MIN,
        "gpu:temperature" | "gpu:unavailable" => 2 * MIN,
        "gpu:hw_slowdown" => 5 * MIN,
        _ if key.starts_with("network:") && key.ends_with("_down") => 2 * MIN,
        _ if key.starts_with("systemd:failed:") => MIN,
        _ if key.starts_with("ci:") && key != "ci:fallback_active" => 15 * MIN,
        "meter:sync" => 5 * MIN,
        "deploy:main_red" => 30 * MIN,
        "ups:on_battery" => 30_000,
        "ups:comms_lost" => MIN,
        _ => 0,
    }
}

/// Splits "label value" pairs such as "charge 48%, runtime 600 s".
fn labelled<'a>(text: &'a str, labels: &[&'a str]) -> Vec<(&'a str, &'a str)> {
    labels
        .iter()
        .copied()
        .zip(text.split(", "))
        .map(|(label, value)| (label, value.strip_prefix(label).unwrap_or(value).trim()))
        .collect()
}

/// The message for an alert key and its stored summary.
pub fn describe(key: &str, summary: &str) -> Message {
    let mut m = describe_text(key, summary);
    if m.buttons.is_empty() {
        m.page("Open dashboard", "/");
    }
    m
}

fn describe_text(key: &str, summary: &str) -> Message {
    if let Some(node) = key.strip_prefix("node:") {
        return node_offline(node, summary);
    }
    if let Some(rest) = key.strip_prefix("service:") {
        return service(rest, summary);
    }
    if key.starts_with("gpu:") {
        return gpu(key, summary);
    }
    if key.starts_with("ups:") {
        return ups(key, summary);
    }
    if key.starts_with("network:") {
        return network(key, summary);
    }
    if key.starts_with("ci:") {
        return ci(key, summary);
    }
    if key.starts_with("deploy:") {
        return deploy(key, summary);
    }
    if key.starts_with("kernel:") || key.starts_with("systemd:") {
        return host(key, summary);
    }
    if let Some((device, rest)) = remote_device(key) {
        return remote(device, rest, summary);
    }
    if key.starts_with("devices:") && !key.starts_with("devices:unsafe_shutdowns:") {
        return devices(
            "factory-gpu",
            key.trim_start_matches("devices:"),
            summary,
            "",
        );
    }
    other(key, summary)
}

fn node_offline(node: &str, summary: &str) -> Message {
    let name = machine(node);
    let mut m = match node {
        "factory-gpu" => Message::new(
            "GPU server is offline",
            "CI Linux jobs and local LLM requests will fail until it's back; the fallback moves CI to GitHub after ~10 min.",
        )
        .next("Usually a power or network blip. Check the PiKVM if it's not back in 10 min."),
        "factory-console" => Message::new(
            "Console is offline",
            "The wall dashboard is dark and nothing watches the GPU server from outside, so a GPU server outage would go unreported.",
        )
        .next("Check it's plugged in and awake; the rest of the factory keeps running."),
        FACTORY_MAC => Message::new(
            "Mac mini is offline",
            "iPhone CI jobs wait for black-mac or stay queued until it's back.",
        )
        .next("Usually a power or network blip. Check it's on if it's not back in 15 min."),
        FACTORY_KVM => Message::new(
            "PiKVM is offline",
            "Remote console access to the GPU server is unavailable; nothing else is affected.",
        )
        .next("Check its power and network cable next time you're there."),
        _ => Message::new(
            format!("{} is offline", machine_title(node)),
            format!("{name} and everything it runs are unreachable until it's back."),
        )
        .next("Usually a power or network blip. Check it if it's not back in 10 min."),
    };
    m.field(
        "Offline for",
        summary
            .split_once(" offline for ")
            .map_or("more than 5 min", |(_, d)| d),
    );
    m.page(&format!("Open {name}"), &format!("/devices/{node}"));
    if node == "factory-gpu" {
        m.button("Open PiKVM", PIKVM_URL);
        m.button("CI fallback status", FALLBACK_STATUS_URL);
    } else if node == FACTORY_MAC {
        m.page("Open CI page", "/ci");
    }
    m.button(
        "Tailscale machines",
        "https://login.tailscale.com/admin/machines",
    );
    m
}

fn service(rest: &str, summary: &str) -> Message {
    let (node, name) = rest.split_once('/').unwrap_or(("factory-gpu", rest));
    let on = machine(node);
    let check_logs = "It usually recovers by itself. If not in 10 min, run `factory-ctl status` and check its logs.";
    let mut m = match name {
        "meter-http" => Message::new(
            format!("LLM meter is down on the {on}"),
            "Local LLM requests fail or go unmetered, and GPU readings stop until it's back.",
        )
        .next(check_logs),
        "ollama-http" => Message::new(
            format!("Ollama is down on the {on}"),
            "Local LLM requests fail until it's back.",
        )
        .next(check_logs),
        "tailscaled" => Message::new(
            format!("Tailscale is down on the {on}"),
            "The dashboard, SSH and CI runner registration over the tailnet may fail; local work keeps running.",
        )
        .next("If it doesn't recover in 10 min, use the PiKVM to check the machine."),
        "amp-runner" => Message::new(
            format!("Amp runner is down on the {on}"),
            "Amp threads that run on this machine can't start until it's back.",
        )
        .next(check_logs),
        "factory-api" => Message::new(
            format!("Factory API health check is failing on the {on}"),
            "The dashboard and these alerts may be incomplete until it's healthy.",
        )
        .next(check_logs),
        "kiosk-static" => Message::new(
            "Dashboard pages aren't loading",
            "The dashboard site isn't being served; the API and alerts still run.",
        )
        .next(check_logs),
        "backup-timer" => Message::new(
            format!("Backup timer is off on the {on}"),
            "Nightly backups won't run until the timer is active again.",
        )
        .next("Check `systemctl status factory-backup.timer` on factory-gpu."),
        "rdp" => Message::new(
            format!("Remote desktop is down on the {on}"),
            "You can't RDP in; everything else is unaffected.",
        )
        .next("It usually recovers by itself; check the desktop session if not."),
        _ => Message::new(
            format!("{name} check is failing on the {on}"),
            format!("{name} isn't answering its health check."),
        )
        .next(check_logs),
    };
    if let Some((checks, error)) = summary
        .split_once(" failing for ")
        .and_then(|(_, s)| s.split_once(": "))
    {
        m.field(
            "Failed checks",
            checks.trim_end_matches(" consecutive checks"),
        );
        m.field("Error", error);
    } else {
        m.field("Details", summary);
    }
    match name {
        "meter-http" | "ollama-http" => m.page("Open LLM page", "/llm"),
        _ => {}
    }
    m.page(&format!("Open {on}"), &format!("/devices/{node}"));
    m
}

fn gpu(key: &str, summary: &str) -> Message {
    let device = "/devices/factory-gpu";
    let mut m = match key {
        "gpu:temperature" => {
            let mut m = Message::new(
                "GPU is overheating",
                "Sustained heat throttles LLM work and can damage the card.",
            )
            .next("Check the fans and airflow; pause heavy jobs if it keeps climbing.");
            if let Some((value, threshold)) = summary
                .strip_prefix("GPU temperature ")
                .and_then(|s| s.split_once(", "))
            {
                m.field("Temperature", value);
                m.field("Limit", threshold);
            } else {
                m.field("Details", summary);
            }
            m
        }
        "gpu:unavailable" => {
            let gone = summary.starts_with("GPU not present on PCI");
            let mut m = Message::new(
                if gone {
                    "GPU has dropped off the bus"
                } else {
                    "GPU isn't responding"
                },
                "Local LLM requests fail or fall back to the CPU, and GPU readings stop.",
            )
            .next("A reboot usually brings it back. That's your call: agents never reboot factory-gpu.");
            m.field(
                "On PCI",
                if gone {
                    "no (fell off the bus)".to_string()
                } else if let Some((_, at)) = summary.split_once("GPU still present on PCI at ") {
                    format!("yes, at {at}")
                } else {
                    "unknown".into()
                },
            );
            if let Some(rest) = summary.split("nvidia-smi failing for ").nth(1) {
                let rest = rest.split("; GPU still present").next().unwrap_or(rest);
                if let Some((how_long, error)) = rest.split_once(": ") {
                    m.field("Failing for", how_long);
                    m.field("nvidia-smi error", error);
                }
            }
            m
        }
        "gpu:hw_slowdown" => {
            let mut m = Message::new(
                "GPU is throttling itself",
                "LLM work runs slower while the GPU's hardware slowdown is on.",
            )
            .next("Usually heat or power: check the fans, airflow and the GPU power cable.");
            if let Some((reasons, active)) = summary
                .strip_prefix("GPU hardware slowdown (")
                .and_then(|s| s.split_once(") active for "))
            {
                m.field("Reasons", reasons);
                m.field("Active for", active);
            } else {
                m.field("Details", summary);
            }
            m
        }
        "gpu:xid" => {
            let codes = summary
                .strip_prefix("NVIDIA Xid ")
                .and_then(|s| s.split_once(" ("))
                .map(|(codes, _)| codes);
            let mut m = Message::new(
                match codes {
                    Some(codes) => format!("GPU driver reported an error (Xid {codes})"),
                    None => "GPU driver reported an error".into(),
                },
                "One Xid is often harmless; repeated ones, or Xid 79, mean the GPU is failing or fell off the bus.",
            )
            .next("Watch for a \"GPU isn't responding\" alert. If Xid lines keep coming, plan a reboot.");
            if let Some((count, line)) = summary
                .split_once(" (")
                .and_then(|(_, s)| s.split_once("): "))
            {
                m.field("New log lines", count.split(' ').next().unwrap_or(count));
                m.field("Newest line", line);
            } else {
                m.field("Details", summary);
            }
            m
        }
        _ => {
            let mut m = Message::new("GPU problem", "The GPU reported a problem.");
            m.field("Details", summary);
            m
        }
    };
    m.page("Open GPU server", device);
    if matches!(key, "gpu:unavailable" | "gpu:xid") {
        m.button("Open PiKVM", PIKVM_URL);
    }
    m
}

fn host(key: &str, summary: &str) -> Message {
    let mut m = if key == "kernel:oom" {
        let killed = summary
            .strip_prefix("OOM killer killed ")
            .and_then(|s| s.split_once(" ("));
        let mut m = Message::new(
            "GPU server ran out of memory",
            match killed {
                Some((process, _)) => {
                    format!(
                        "The kernel killed {process} to free memory, so whatever it ran stopped."
                    )
                }
                None => "The kernel killed a process to free memory.".into(),
            },
        )
        .next("Check that the killed service restarted and what was using the memory.");
        if let Some((process, rest)) = killed {
            m.field("Killed", process);
            if let Some((count, line)) = rest.split_once("): ") {
                m.field("Kills", count.split(' ').next().unwrap_or(count));
                m.field("Newest line", line);
            }
        } else {
            m.field("Details", summary);
        }
        m
    } else if key == "kernel:hardware" {
        let mut m = Message::new(
            "GPU server logged hardware errors",
            "Memory, disk or PCIe errors can corrupt data or come before a failure.",
        )
        .next(
            "Check the device page for the part involved; repeated errors mean it needs replacing.",
        );
        if let Some((kinds, rest)) = summary
            .strip_prefix("kernel hardware errors (")
            .and_then(|s| s.split_once("): "))
        {
            m.field("Kind", kinds);
            let (count, newest) = rest.split_once("; newest: ").unwrap_or((rest, ""));
            m.field("New log lines", count.split(' ').next().unwrap_or(count));
            m.field("Newest line", newest);
        } else {
            m.field("Details", summary);
        }
        m
    } else if let Some(unit) = key.strip_prefix("systemd:failed:") {
        let mut m = Message::new(
            format!("{unit} failed on the GPU server"),
            "That service is stopped until it's restarted or fixed.",
        )
        .next(format!("Check `journalctl -u {unit}` on factory-gpu."));
        m.field("Unit", unit);
        m
    } else if let Some(unit) = key.strip_prefix("systemd:restart_loop:") {
        let mut m = Message::new(
            format!("{unit} keeps restarting on the GPU server"),
            "It crashes and restarts over and over, so it's mostly down.",
        )
        .next(format!(
            "Check `journalctl -u {unit}` on factory-gpu for the crash."
        ));
        m.field("Unit", unit);
        if let Some(count) = summary
            .split_once(" restarted ")
            .and_then(|(_, s)| s.split(' ').next())
        {
            m.field("Restarts in 15 min", count);
        }
        m
    } else {
        let mut m = Message::new("GPU server problem", "The GPU server reported a problem.");
        m.field("Details", summary);
        m
    };
    m.page("Open GPU server", "/devices/factory-gpu");
    m
}

/// factory-gpu's own device keys (`rest` without the `devices:` prefix) and the generic
/// remote-device keys. `label` is the "<id>: " prefix remote summaries start with.
fn devices(node: &str, rest: &str, summary: &str, label: &str) -> Message {
    let on = machine(node);
    let summary = summary.strip_prefix(label).unwrap_or(summary);
    let mut m = if let Some(fan) = rest.strip_prefix("fan:") {
        let mut m = Message::new(
            format!("{} fan {fan} stopped", machine_title(node)),
            "Less cooling, so CPU or GPU temperatures can climb.",
        )
        .next("Check the fan and its cable; watch the temperatures on the device page.");
        if let Some((now, before)) = summary
            .split_once(" stopped: ")
            .and_then(|(_, s)| s.split_once("; it reported "))
        {
            m.field("Now", now.split(" in ").next().unwrap_or(now));
            m.field("Before", before.trim_end_matches(" before"));
        } else {
            m.field("Details", summary);
        }
        m
    } else if let Some(fs) = rest.strip_prefix("fs:") {
        let (id, kind) = fs.rsplit_once(':').unwrap_or((fs, ""));
        let (id, kind, level) = match kind {
            "warning" | "critical" => {
                let (id, what) = id.rsplit_once(':').unwrap_or((id, ""));
                (id, what, kind)
            }
            _ => (id, kind, ""),
        };
        match kind {
            "filling" => {
                let mut m = Message::new(
                    format!("Disk {id} on the {on} is filling fast"),
                    "At this rate it fills up within a day, and then writes fail.",
                )
                .next("Find what's writing (logs, CI caches, models) and clear it.");
                if let Some((rate, rest)) = summary
                    .split_once(" filling fast: ")
                    .and_then(|(_, s)| s.split_once(", full in about "))
                {
                    m.field("Growing", rate);
                    let (full, free) = rest.split_once(" (").unwrap_or((rest, ""));
                    m.field("Full in", format!("about {full}"));
                    m.field("Free", free.trim_end_matches(')').trim_end_matches(" free"));
                } else {
                    m.field("Details", summary);
                }
                m
            }
            _ => {
                let inodes = kind == "inodes";
                let mut m = Message::new(
                    if inodes {
                        format!("Disk {id} on the {on} is running out of inodes")
                    } else {
                        format!("Disk {id} on the {on} is almost full")
                    },
                    if level == "critical" {
                        "Writes fail once it's full: databases, logs and builds stop."
                    } else {
                        "Writes fail if it fills up: databases, logs and builds would stop."
                    },
                )
                .next("Clear caches, old logs or build output on it.");
                if let Some((value, threshold)) = summary
                    .rsplit_once(" (")
                    .map(|(s, t)| (s.rsplit(' ').next().unwrap_or(s), t.trim_end_matches(')')))
                {
                    m.field("Used", value);
                    m.field("Alert level", threshold);
                } else {
                    m.field("Details", summary);
                }
                m
            }
        }
    } else if let Some(drive) = rest.strip_prefix("smart:") {
        let mut m = Message::new(
            format!("Disk {drive} on the {on} is failing its health check"),
            "SMART says the drive may fail soon; data on it is at risk.",
        )
        .next("Make sure backups are current and plan a replacement.");
        m.field("Drive", drive);
        m
    } else if rest.starts_with("cpu:temperature") {
        let sustained = rest.ends_with(":sustained");
        let critical = rest.ends_with(":critical");
        let mut m = Message::new(
            if sustained {
                format!("{} CPU has been hot for 15 min", machine_title(node))
            } else {
                format!("{} CPU is hot", machine_title(node))
            },
            if critical || sustained {
                "The CPU is throttling, and it shuts down if it gets hotter."
            } else {
                "The CPU may throttle, so builds and jobs run slower."
            },
        )
        .next("Check the fans and airflow, and what's keeping the CPU busy.");
        if let Some((value, threshold)) = summary
            .strip_prefix("CPU temperature ")
            .and_then(|s| s.split_once(" ("))
        {
            m.field("Temperature", value.replace(" C", " °C"));
            m.field(
                "Alert level",
                threshold.trim_end_matches(')').replace(" C", " °C"),
            );
        } else {
            m.field("Details", summary);
        }
        m
    } else if rest == "power:discharging-on-mains" {
        let mut m = Message::new(
            format!("{} battery is draining on mains power", machine_title(node)),
            "The charger is unplugged or not keeping up; it shuts down when the battery runs out.",
        )
        .next("Check the power adapter and cable.");
        m.field("Details", summary);
        m
    } else if rest == "power:battery-low" {
        let mut m = Message::new(
            format!("{} battery is below 30%", machine_title(node)),
            "It shuts down soon unless power comes back.",
        )
        .next("Plug it in or check the outlet.");
        m.field("Details", summary);
        m
    } else if rest == "telemetry" {
        let mut m = Message::new(
            format!("{} stopped reporting readings", machine_title(node)),
            "The dashboard shows stale data and its device alerts can't fire.",
        )
        .next(format!("Check the devices agent on {node}."));
        m.field(
            "Last reading",
            summary
                .split_once("no fast sample for ")
                .map_or(summary.to_string(), |(_, s)| format!("{s} ago")),
        );
        m
    } else {
        let mut m = Message::new(
            format!("{} reported a problem", machine_title(node)),
            "A device check failed.",
        );
        m.field("Details", summary);
        m
    };
    m.page(&format!("Open {on}"), &format!("/devices/{node}"));
    m
}

fn remote(device: &str, rest: &str, summary: &str) -> Message {
    let label = format!("{device}: ");
    let body = summary.strip_prefix(&label).unwrap_or(summary);
    if device == FACTORY_KVM && rest.starts_with("kvmd:") {
        let mut m = if rest == "kvmd:temperature" {
            Message::new(
                "PiKVM is overheating",
                "It may throttle or reboot, and remote console access goes with it.",
            )
            .next("Check its airflow and that it isn't covered.")
        } else {
            Message::new(
                "PiKVM is throttling",
                "Undervoltage or heat can make remote console access unreliable.",
            )
            .next("Check its power supply; undervoltage usually means a weak adapter or cable.")
        };
        if let Some(temp) = body
            .strip_prefix("kvmd CPU temperature ")
            .and_then(|s| s.split(',').next())
        {
            m.field("CPU temperature", temp.replace(" C", " °C"));
            m.field("Alert level", format!("{} °C", crate::kvm::HOT_C));
        } else if let Some(flags) = body
            .strip_prefix("kvmd reports ")
            .and_then(|s| s.split_once(" now in "))
        {
            m.field("Flags", flags.0);
        } else {
            m.field("Details", body);
        }
        m.button("Open PiKVM", PIKVM_URL);
        m.page("Open PiKVM page", &format!("/devices/{FACTORY_KVM}"));
        return m;
    }
    if device == FACTORY_MAC && rest == "disk:low_free" {
        let mut m = Message::new(
            "Mac mini is low on disk space",
            "iOS builds fail once the disk fills.",
        )
        .next(
            "The agent clears caches itself; if it stays low, clear DerivedData or old simulators.",
        );
        if let Some((free, of)) = body
            .split_once("free space: ")
            .and_then(|(_, s)| s.split_once(" free ("))
        {
            m.field("Free", free);
            m.field("Free space", of.split(')').next().unwrap_or(of));
        } else {
            m.field("Details", body);
        }
        m.page("Open Mac mini", &format!("/devices/{FACTORY_MAC}"));
        m.page("Open CI page", "/ci");
        return m;
    }
    if platform_alert(&format!("devices:{device}:{rest}")).is_some() {
        let on = machine(device);
        let name = machine_title(device);
        let mut m = match rest {
            "battery:health_drop" => Message::new(
                format!("{name} battery health dropped"),
                "It runs for less time on battery during an outage.",
            )
            .next("Nothing urgent; plan a battery replacement if it keeps dropping."),
            "t2:drivers" => Message::new(
                format!("{name} lost a T2 driver"),
                "Fan control, the keyboard or the sensors may stop working, so it can overheat.",
            )
            .next(format!("Rebooting {device} usually reloads the drivers.")),
            "cooling:fan_stopped" => Message::new(
                format!("{name} fan stopped while it's hot"),
                "It can overheat and shut down.",
            )
            .next("Check the fan; move it somewhere cooler meanwhile."),
            "kernel:oom" => Message::new(
                format!("{name} ran out of memory"),
                "The kernel killed a process; the kiosk may have restarted.",
            )
            .next("Check the kiosk came back; repeated kills mean a memory leak."),
            "kiosk:liveness" => Message::new(
                format!("{name} isn't showing the dashboard"),
                "The wall display is blank, off or frozen.",
            )
            .next("Check the screen is on and Chrome is running."),
            _ => {
                let unit = rest.trim_start_matches("systemd:failed:");
                Message::new(
                    format!("{unit} failed on the {on}"),
                    "That service is stopped until it's restarted or fixed.",
                )
                .next(format!("Check `journalctl -u {unit}` on {device}."))
            }
        };
        m.field("Details", body);
        m.page(&format!("Open {on}"), &format!("/devices/{device}"));
        return m;
    }
    devices(device, rest, summary, &label)
}

fn ups(key: &str, summary: &str) -> Message {
    let (_, detail) = summary.split_once(": ").unwrap_or((summary, ""));
    let mut m = match key {
        "ups:on_battery" => Message::new(
            "Power is out: UPS is on battery",
            "The factory runs on battery and shuts down cleanly when the charge or runtime reaches its limit.",
        )
        .next("Nothing to do if power returns soon. If only the factory lost power, check the breaker."),
        "ups:low_battery" => Message::new(
            "UPS battery is low",
            "The factory shuts down cleanly soon unless power returns.",
        )
        .next("Save anything in progress; it comes back by itself when power returns."),
        "ups:replace_battery" => Message::new(
            "UPS battery needs replacing",
            "It may not carry the factory through the next outage.",
        )
        .next("Order a replacement battery for the CyberPower UPS."),
        "ups:comms_lost" => Message::new(
            "Can't read the UPS",
            "A power outage wouldn't be detected, and the clean shutdown might not run.",
        )
        .next("Check the UPS USB cable and the NUT service on factory-gpu."),
        _ => Message::new(
            "UPS self-test failed",
            "The battery may not hold up in an outage; this is the replace-battery signal.",
        )
        .next("Plan a battery replacement; rerun the self-test from the UPS page to confirm."),
    };
    let readings = if key == "ups:comms_lost" || key.starts_with("ups:self_test:") {
        let (reason, rest) = detail.split_once("; ").unwrap_or((detail, ""));
        m.field(
            if key == "ups:comms_lost" {
                "Last read"
            } else {
                "Result"
            },
            reason,
        );
        rest
    } else {
        detail
    };
    let (readings, rest) = readings.split_once("; ").unwrap_or((readings, ""));
    for (label, value) in labelled(readings, &["charge", "runtime", "load", "input"]) {
        if key == "ups:comms_lost" && value == "unknown" {
            continue;
        }
        m.field(&capitalized(label), value);
    }
    if let Some(thresholds) = rest.strip_prefix("shutdown thresholds: ") {
        let limits = labelled(thresholds, &["charge", "runtime"])
            .into_iter()
            .map(|(_, v)| v)
            .collect::<Vec<_>>();
        m.field("Shuts down at", limits.join(" or "));
    }
    m.page("Open UPS page", "/ups");
    m
}

fn network(key: &str, summary: &str) -> Message {
    let mut m = match key {
        "network:lan_down" => Message::new(
            "Local network is down",
            "The factory machines can't reach the router, so the internet, CI and the dashboard are down too.",
        )
        .next("Check the router and switch have power; use the PiKVM if the GPU server is unreachable."),
        "network:wan_down" => Message::new(
            "Internet is down",
            "CI, GitHub, cloud LLMs and off-site backups can't connect; local work keeps running.",
        )
        .next("Check the modem lights. If it's the ISP, wait it out."),
        "network:dns_down" => Message::new(
            "DNS isn't resolving",
            "Anything that looks up a name online fails, even though the link is up.",
        )
        .next("Check the router's DNS settings or its upstream resolver."),
        "network:throughput_low" => Message::new(
            "Internet is slower than usual",
            "Downloads, uploads and CI caches are slow; nothing is down.",
        )
        .next("Usually the ISP. It clears by itself on the next fast speed test."),
        "network:speedtest_failing" => Message::new(
            "Internet speed tests keep failing",
            "The network page has no fresh speed readings; the link itself may be fine.",
        )
        .next("Check the speed test service on the GPU server."),
        _ => Message::new("Network problem", "The network monitor reported a problem."),
    };
    if key.ends_with("_down") {
        if let Some((elapsed, rest)) = summary
            .split_once(" for ")
            .and_then(|(_, s)| s.split_once(": "))
        {
            m.field("Down for", elapsed);
            let (cause, peaks) = rest.split_once("; ").unwrap_or((rest, ""));
            m.field("Cause", cause);
            for peak in peaks.split(", ").filter(|s| !s.is_empty()) {
                if let Some((label, value)) =
                    peak.strip_prefix("peak ").and_then(|s| s.split_once(' '))
                {
                    m.field(&format!("Peak {label}"), value);
                }
            }
        } else {
            m.field("Details", summary);
        }
    } else if key == "network:throughput_low" {
        if let Some((threshold, rates)) = summary.split_once(": ") {
            m.field(
                "Alert level",
                threshold
                    .strip_prefix("network throughput ")
                    .unwrap_or(threshold),
            );
            if let Some((download, upload)) = rates.split_once("; ") {
                m.field("Download", download.trim_start_matches("download "));
                m.field("Upload", upload.trim_start_matches("upload "));
            }
        }
    } else {
        m.field(
            "Last tests",
            summary
                .split_once("did not finish: ")
                .map_or(summary, |(_, s)| s),
        );
    }
    m.page("Open network page", "/network");
    m
}

fn ci(key: &str, summary: &str) -> Message {
    let mut m = match key {
        "ci:stuck_queue" => {
            let mut m = Message::new(
                "CI job is stuck in the queue",
                "A job has waited over 15 min even though a matching self-hosted runner is idle, so builds are blocked.",
            )
            .next("Usually a runner that's wedged or registered wrong. Restart the idle runner named below.");
            if let Some((count, jobs)) = summary.split_once(" queued over ") {
                m.field("Stuck jobs", count.split(' ').next().unwrap_or(count));
                if let Some((_, jobs)) = jobs.split_once(": ") {
                    // Jobs are "repo · workflow / job (N min; idle: runners)", joined by "; ".
                    let first = jobs.split_once(')').map_or(jobs, |(first, _)| first);
                    let (job, rest) = first.split_once(" (").unwrap_or((first, ""));
                    m.field("Job", job);
                    if let Some((wait, idle)) = rest.split_once("; idle: ") {
                        m.field("Waiting", wait);
                        m.field("Idle runner", idle);
                    }
                }
            } else {
                m.field("Details", summary);
            }
            m
        }
        "ci:linux_slots" => {
            let mut m = Message::new(
                "Some CI Linux runners are offline",
                "Linux jobs run on fewer slots, so they queue longer.",
            )
            .next("Check the runner services on the GPU server (`factory-ctl status`).");
            if let Some((online, rest)) = summary.split_once(" Linux runner slots online") {
                m.field("Online", online);
                if let Some(offline) = rest
                    .split_once("(offline: ")
                    .map(|(_, s)| s.trim_end_matches(')'))
                {
                    m.field("Offline", offline);
                }
            } else {
                m.field("Details", summary);
            }
            m
        }
        "ci:mac_offline" => {
            let mut m = Message::new(
                "No Mac mini CI runner is online",
                "iPhone jobs wait for black-mac or stay queued until a Mac mini runner is back.",
            )
            .next("Check the Mac mini is on and its runner LaunchDaemons are loaded.");
            if let Some(detail) = summary
                .split_once(" (")
                .and_then(|(_, s)| s.split_once(')'))
                .map(|(d, _)| d)
            {
                m.field("Runners", detail);
            } else {
                m.field("Details", summary);
            }
            m
        }
        "ci:fallback_active" => {
            let mut m = Message::new(
                "CI moved to GitHub-hosted runners",
                "No factory Linux runner was online, so Linux jobs run on GitHub (slower, billed minutes) until the GPU server's runners return.",
            )
            .next("Bring the runners on the GPU server back; CI switches back by itself.");
            if let Some(repos) = summary
                .split_once(", so ")
                .and_then(|(_, s)| s.split(' ').next())
            {
                m.field("Repositories moved", repos);
            }
            m
        }
        "ci:fallback_check" => {
            let mut m = Message::new(
                "CI fallback check is failing",
                "If the factory runners go down, CI won't move to GitHub by itself.",
            )
            .next("Open the fallback status page to see the error.");
            m.field(
                "Details",
                summary
                    .strip_prefix("CI fallback check failing: ")
                    .unwrap_or(summary),
            );
            m
        }
        _ => {
            let mut m = Message::new("CI problem", "The CI monitor reported a problem.");
            m.field("Details", summary);
            m
        }
    };
    match key {
        "ci:fallback_active" | "ci:fallback_check" => {
            m.button("Fallback status", FALLBACK_STATUS_URL);
            m.page("Open CI page", "/ci");
            m.button("GitHub runners", RUNNERS_URL);
        }
        "ci:stuck_queue" => {
            m.page("Open CI page", "/ci");
            m.button("GitHub runners", RUNNERS_URL);
        }
        "ci:mac_offline" => {
            m.page("Open CI page", "/ci");
            m.page("Open Mac mini", &format!("/devices/{FACTORY_MAC}"));
            m.button("GitHub runners", RUNNERS_URL);
        }
        _ => {
            m.page("Open CI page", "/ci");
            m.button("GitHub runners", RUNNERS_URL);
            m.button("Fallback status", FALLBACK_STATUS_URL);
        }
    }
    m
}

fn deploy(key: &str, summary: &str) -> Message {
    let mut m = match key {
        "deploy:stale" => Message::new(
            "Auto-deploy has stopped checking main",
            "New commits on main won't reach the GPU server.",
        )
        .next("Check `factory-autodeploy.timer` with `factory-ctl status`."),
        "deploy:main_red" => Message::new(
            "main is still failing CI",
            "Auto-deploy keeps the running build until main is green again.",
        )
        .next("Open the failed run; whoever pushed last usually fixes it forward."),
        "deploy:failed" => Message::new(
            if summary.contains(" rolled back ") {
                "Deploy failed and was rolled back"
            } else {
                "Deploy failed"
            },
            "The GPU server keeps running the previous build; it retries with the next commit on main.",
        )
        .next("Read the failing probe below and push a fix to main."),
        _ => Message::new("Deploy problem", "Auto-deploy reported a problem."),
    };
    match key {
        "deploy:main_red" => {
            if let Some(sha) = summary
                .strip_prefix("main ")
                .and_then(|s| s.split(' ').next())
            {
                m.field("Commit", sha);
            }
        }
        "deploy:failed" => {
            if let Some((what, detail)) = summary
                .strip_prefix("auto-deploy of ")
                .and_then(|s| s.split_once(": "))
            {
                let (sha, action) = what.split_once(' ').unwrap_or((what, ""));
                m.field("Commit", sha);
                if let Some(components) = action.strip_prefix("rolled back ") {
                    m.field("Rolled back", components);
                }
                m.field("Detail", detail);
            } else {
                m.field("Details", summary);
            }
        }
        _ => m.field(
            "Last check",
            summary
                .strip_prefix("auto-deploy has not checked main for ")
                .map_or(summary.to_string(), |s| format!("{s} ago")),
        ),
    }
    m.button(
        "GitHub Actions",
        format!("{REPO_URL}/actions?query=branch%3Amain"),
    );
    m.page("Open GPU server", "/devices/factory-gpu");
    m
}

fn other(key: &str, summary: &str) -> Message {
    if key.starts_with("pricing:") {
        let rest = summary.strip_prefix("pricing.changed: ").unwrap_or(summary);
        let (family, model) = rest
            .strip_prefix("new ")
            .and_then(|s| s.split_once(" reference model pending: "))
            .unwrap_or(("LLM", rest));
        let model = model.trim_end_matches(" (confirm on the dashboard)");
        let mut m = Message::new(
            format!("New {family} pricing model needs confirming"),
            format!("{family} costs use the old reference model until you confirm the new one."),
        )
        .next("Confirm it on the LLM page.");
        m.field("Family", family);
        m.field("Pending model", model);
        m.page("Open LLM page", "/llm");
        return m;
    }
    let mut m = match key {
        "meter:sync" => {
            let mut m = Message::new(
                "LLM usage isn't syncing",
                "The dashboard's usage and spend numbers fall behind until it catches up.",
            )
            .next("Usually the meter restarting. Check the meter if the gap passes 15 min.");
            m.field(
                "No sync for",
                summary
                    .strip_prefix("meter sync gap: no successful sync for ")
                    .unwrap_or(summary),
            );
            m.page("Open LLM page", "/llm");
            m
        }
        "backup:status" => {
            let mut m = Message::new(
                "Backups need attention",
                "Recent data might not be recoverable if the GPU server's disk fails.",
            )
            .next(
                "Check the failing part below; one failed run usually retries by itself tonight.",
            );
            let problems = summary.strip_prefix("backup: ").unwrap_or(summary);
            for (index, problem) in problems.split("; ").enumerate() {
                m.field(if index == 0 { "Problem" } else { "Also" }, problem);
            }
            m.page("Open GPU server", "/devices/factory-gpu");
            m
        }
        "clock:ntp" => {
            let mut m = Message::new(
                "GPU server clock isn't synced",
                "Pricing refreshes and data writes are paused until the time is right.",
            )
            .next("Usually NTP can't reach its servers. Check `timedatectl` on factory-gpu.");
            m.page("Open GPU server", "/devices/factory-gpu");
            m
        }
        _ if key.starts_with("retention:") => {
            let side = key.trim_start_matches("retention:");
            let mut m = Message::new(
                format!(
                    "Old {} request data isn't being pruned",
                    if side == "meter" { "meter" } else { "API" }
                ),
                "The request database keeps growing past 365 days until pruning resumes.",
            )
            .next(
                "Usually resumes once rollups and costs catch up; check the detail if it doesn't.",
            );
            if let Some((how_long, rest)) = summary
                .split_once(" not pruning for ")
                .and_then(|(_, s)| s.split_once(" ("))
            {
                m.field("Not pruning for", how_long);
                let (status, detail) = rest.split_once("): ").unwrap_or((rest, ""));
                m.field("Status", status);
                m.field("Detail", detail);
            } else {
                m.field("Details", summary);
            }
            m.page("Open LLM page", "/llm");
            m
        }
        _ if key.starts_with("devices:unsafe_shutdowns:") => {
            let mut m = Message::new(
                "GPU server shut down uncleanly",
                "Power was cut or it crashed; disks and databases are checked on the next boot.",
            )
            .next(
                "Look for a UPS or power event around this time; repeated ones point at the PSU.",
            );
            if let Some((drive, counts)) = summary
                .strip_prefix("factory-gpu: unclean shutdown recorded on ")
                .and_then(|s| s.rsplit_once(" ("))
            {
                m.field("Drive", drive);
                m.field("Unclean shutdowns", counts.trim_end_matches(')'));
            } else {
                m.field("Details", summary);
            }
            m.page("Open GPU server", "/devices/factory-gpu");
            m.page("Open UPS page", "/ups");
            m
        }
        _ => {
            let mut m = Message::new("Factory alert", "A factory check reported a problem.");
            m.field("Details", summary);
            m
        }
    };
    if m.buttons.is_empty() {
        m.page("Open dashboard", "/");
    }
    m
}
