use factory_ups_control::{Config, Control, guard, store::Store};
use reqwest::Client;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    net::{SocketAddr, TcpListener},
    os::fd::OwnedFd,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::sync::RwLock;

// A spawned child retains copies of locked fds until exec. Exclude shim spawns
// while calls can hold file locks; calls in separate harnesses still run together.
static SHIM_FORK_GATE: RwLock<()> = RwLock::const_new(());
/// Production waits 10 s; the fake NUT answers PENDING forever, so any bound works.
const TRACKING_TIMEOUT: Duration = Duration::from_secs(1);

fn uid() -> u32 {
    fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find(|l| l.starts_with("Uid:"))
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn proc_fixtures_and_guard_fail_closed() {
    let header = "sl local_address rem_address st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode\n";
    let v4 = format!(
        "{header}0: 0100007F:C123 0100007F:1F9A 01 00000000:00000000 00:00000000 00000000 1234 0 99\n1: 0100007F:1F9A 0100007F:C123 01 00000000:00000000 00:00000000 00000000 999 0 100\n"
    );
    let peer: SocketAddr = "127.0.0.1:49443".parse().unwrap();
    let local = "127.0.0.1:8090".parse().unwrap();
    assert_eq!(guard::owner(&v4, peer, local), Some(1234));
    assert_eq!(guard::owner(&v4.replace(" 01 ", " 06 "), peer, local), None);
    assert_eq!(
        guard::owner(&v4.replace("0100007F:C123", "0200007F:C123"), peer, local),
        None
    );
    assert_eq!(guard::owner("malformed\n", peer, local), None);
    let v6 = format!(
        "{header}0: 00000000000000000000000001000000:C123 00000000000000000000000001000000:1F9A 01 0:0 00:0 0 77 0 12\n"
    );
    assert_eq!(
        guard::owner(
            &v6,
            "[::1]:49443".parse().unwrap(),
            "[::1]:8090".parse().unwrap()
        ),
        Some(77)
    );
    for (table, peer, local, uid) in [
        (&v4, peer, local, 1234),
        (
            &v6,
            "[::1]:49443".parse().unwrap(),
            "[::1]:8090".parse().unwrap(),
            77,
        ),
    ] {
        let mut repeated: Vec<_> = table.lines().nth(1).unwrap().split_whitespace().collect();
        let inode = repeated[9];
        repeated[0] = "9:";
        repeated[4] = "00000001:00000000";
        let duplicate = format!("{table}{}\n", repeated.join(" "));
        assert_eq!(guard::owner(&duplicate, peer, local), Some(uid));
        repeated[9] = "101";
        let conflicting_inode = format!("{table}{}\n", repeated.join(" "));
        assert_eq!(guard::owner(&conflicting_inode, peer, local), None);
        repeated[9] = inode;
        repeated[7] = "4321";
        let conflicting_uid = format!("{table}{}\n", repeated.join(" "));
        assert_eq!(guard::owner(&conflicting_uid, peer, local), None);
    }
    let allowed: Vec<String> = vec!["DGarbs51@github".into()];
    assert!(guard::authorize(
        peer,
        Some(0),
        0,
        Some(&allowed[0]),
        &allowed
    ));
    for (address, owner, login) in [
        (peer, Some(12), Some("DGarbs51@github")),
        (peer, None, Some("DGarbs51@github")),
        (peer, Some(0), None),
        (peer, Some(0), Some("other")),
        (
            "192.0.2.1:49443".parse().unwrap(),
            Some(0),
            Some("DGarbs51@github"),
        ),
    ] {
        assert!(!guard::authorize(address, owner, 0, login, &allowed));
    }
}

struct Harness {
    dir: tempfile::TempDir,
    children: Vec<Child>,
    server: tokio::task::JoinHandle<()>,
    control: Arc<Control>,
    client: Client,
    url: String,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
fn shim(script: PathBuf) -> (Command, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut command = Command::new("python3");
    // Pass the bound listener as stdin so no other harness can claim its port.
    command
        .arg("-c")
        .arg(
            r#"import runpy, socket, socketserver, sys
def server_bind(self):
    self.socket.close()
    self.socket = socket.socket(fileno=0)
    self.server_address = self.socket.getsockname()
socketserver.TCPServer.server_bind = server_bind
runpy.run_path(sys.argv.pop(1), run_name="__main__")
"#,
        )
        .arg(script)
        .arg(port.to_string())
        .stdin(Stdio::from(OwnedFd::from(listener)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    (command, port)
}

impl Harness {
    async fn new(trusted: u32) -> Self {
        Self::with_hostname(trusted, "synthetic-host").await
    }

    async fn with_hostname(trusted: u32, hostname: &str) -> Self {
        // No test client runs as UID u32::MAX, the kernel's invalid UID.
        Self::build(trusted, hostname, u32::MAX).await
    }

    async fn build(trusted: u32, hostname: &str, service_uid: u32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("ups-status"), "OL").unwrap();
        fs::write(root.join("serve-login"), "DGarbs51@github").unwrap();
        fs::create_dir(root.join("credentials")).unwrap();
        fs::write(
            root.join("credentials/nut-password"),
            "test-secret-nut-NEVER-LOG",
        )
        .unwrap();
        fs::write(
            root.join("credentials/slack-bot-token"),
            "test-secret-slack-NEVER-LOG",
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap();
        let shims = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts/sandbox-shims");
        let (mut nut_shim, nut) = shim(shims.join("fake-upsd.py"));
        let (mut slack_shim, slack) = shim(shims.join("fake-serve.py"));
        let children = {
            let _spawn = SHIM_FORK_GATE.write().await;
            vec![
                nut_shim.arg(root.join("ups-status")).spawn().unwrap(),
                slack_shim
                    .arg(listen.port().to_string())
                    .arg(root)
                    .spawn()
                    .unwrap(),
            ]
        };
        let db_path = root.join("audit.db");
        Store::open(db_path.clone(), true)
            .await
            .unwrap()
            .0
            .close()
            .await
            .unwrap();
        let control = Control::open(Config {
            db_path,
            listen,
            nut_addr: format!("127.0.0.1:{nut}").parse().unwrap(),
            tracking_timeout: TRACKING_TIMEOUT,
            trusted_peer_uid: trusted,
            service_uid,
            allowed_logins: vec!["DGarbs51@github".into(), "metacometdave@github".into()],
            hostname: hostname.into(),
            boot_id: "test-boot".into(),
            credential_dir: root.join("credentials"),
            slack_url: format!("http://127.0.0.1:{slack}/slack/chat.postMessage"),
        })
        .await
        .unwrap();
        let router = control.router();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            dir,
            children,
            server,
            control,
            client: Client::builder().no_proxy().build().unwrap(),
            url: format!("http://{listen}"),
        }
    }
    async fn selftest(&self, uptime_seconds: f64) -> anyhow::Result<Value> {
        let _action = SHIM_FORK_GATE.read().await;
        self.control.selftest(uptime_seconds).await
    }
    async fn flush_notifications(&self) -> anyhow::Result<()> {
        let _notifications = SHIM_FORK_GATE.read().await;
        self.control.flush_notifications().await
    }
    async fn request(&self, path: &str, login: Option<&str>, body: Option<Value>) -> (u16, Value) {
        let _action = SHIM_FORK_GATE.read().await;
        let mut request = if let Some(body) = body {
            self.client.post(format!("{}{path}", self.url)).json(&body)
        } else {
            self.client.get(format!("{}{path}", self.url))
        };
        if let Some(login) = login {
            request = request.header("Tailscale-User-Login", login);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap())
    }
    async fn prepare(&self, name: &str, value: Option<&str>) -> (u16, Value) {
        self.request(
            "/v1/actions",
            Some("DGarbs51@github"),
            Some(json!({"action":name,"value":value})),
        )
        .await
    }
    async fn confirm(&self, pending: &Value) -> (u16, Value) {
        self.request(
            &format!("/v1/actions/{}/confirm", pending["id"]),
            Some("DGarbs51@github"),
            Some(json!({"phrase":pending["confirm_phrase"]})),
        )
        .await
    }
    fn fixture(&self, values: Value) {
        fs::write(self.dir.path().join("ups-values.json"), values.to_string()).unwrap();
    }
    fn sql(&self, sql: &str) {
        Connection::open(self.dir.path().join("audit.db"))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }
    fn received(&self) -> String {
        fs::read_to_string(self.dir.path().join("ups-received.log")).unwrap_or_default()
    }

    fn posts(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.path().join("slack-posts.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[tokio::test]
async fn guard_notifications_have_complete_escaped_block_kit_payloads() {
    for (login, expected_login) in [
        (None, "unidentified"),
        (
            Some("<!channel> & <http://x|y> http://x @here"),
            "&lt;!channel&gt; &amp; &lt;http://x|y&gt; http://x @here",
        ),
    ] {
        let h = Harness::with_hostname(uid(), "host<&>").await;
        assert_eq!(h.request("/v1/state", login, None).await.0, 403);
        h.sql("UPDATE audit SET ts_ms=1709164800123");
        h.flush_notifications().await.unwrap();
        assert_eq!(
            h.posts(),
            vec![json!({
                "channel":"C0C9N9HCRG8",
                "text":":warning: Degraded: UPS control blocked an untrusted request. Nothing on the UPS changed; the request came from a login or peer that may not...",
                "unfurl_links":false,
                "unfurl_media":false,
                "attachments":[{"color":"#9D7812","blocks":[
                    {"type":"section","text":{"type":"mrkdwn","verbatim":true,"text":":warning: *Degraded · UPS control blocked an untrusted request*"}},
                    {"type":"section","text":{"type":"mrkdwn","verbatim":true,"text":"Nothing on the UPS changed; the request came from a login or peer that may not control it."}},
                    {"type":"section","text":{"type":"mrkdwn","verbatim":true,"text":"*Next:* If that wasn't you, check the login below on the UPS page audit log."}},
                    {"type":"section","fields":[
                        {"type":"mrkdwn","verbatim":true,"text":format!("*Login*\n{expected_login}")},
                        {"type":"mrkdwn","verbatim":true,"text":"*Action*\nidentity guard"},
                        {"type":"mrkdwn","verbatim":true,"text":"*Result*\nuntrusted peer or identity"}
                    ]},
                    {"type":"actions","elements":[{"type":"button","action_id":"open_dashboard","text":{"type":"plain_text","text":"Open dashboard","emoji":true},"url":"https://factory-gpu.bearded-pompano.ts.net/ups"}]},
                    {"type":"context","elements":[{"type":"mrkdwn","verbatim":true,"text":"`audit #1` · host&lt;&amp;&gt; · Opened <!date^1709164800^{date_short_pretty} {time}|2024-02-29 00:00:00 UTC>"}]}
                ]}]
            })]
        );
        h.flush_notifications().await.unwrap();
        assert_eq!(h.posts().len(), 1, "delivered audit must not be reposted");
    }
}

#[tokio::test]
async fn outbox_notifications_escape_all_values_and_classify_outcomes() {
    let h = Harness::new(uid()).await;
    let row = factory_ups_control::store::Row {
        id: 0,
        ts_ms: 1_709_164_800_123,
        event: "request".into(),
        login: Some("login<&>".into()),
        action: Some("action<&>".into()),
        value: Some("value<&>".into()),
        old_value: Some("old<&>".into()),
        result: "result<&>".into(),
        nut_response: None,
        boot_id: "test-boot".into(),
        attempted: false,
        executed: false,
        tracking_status: None,
        tracking_id: None,
    };
    h.control.store.append(row.clone(), true).await.unwrap();
    h.flush_notifications().await.unwrap();
    assert_eq!(
        h.posts(),
        vec![json!({
            "channel":"C0C9N9HCRG8",
            "text":":information_source: Info: UPS control: action&lt;&amp;&gt;. Recorded in the UPS audit log.",
            "unfurl_links":false,
            "unfurl_media":false,
            "attachments":[{"color":"#728894","blocks":[
                {"type":"section","text":{"type":"mrkdwn","verbatim":true,"text":":information_source: *Info · UPS control: action&lt;&amp;&gt;*"}},
                {"type":"section","text":{"type":"mrkdwn","verbatim":true,"text":"Recorded in the UPS audit log."}},
                {"type":"section","text":{"type":"mrkdwn","verbatim":true,"text":"*Next:* Nothing to do."}},
                {"type":"section","fields":[
                    {"type":"mrkdwn","verbatim":true,"text":"*Login*\nlogin&lt;&amp;&gt;"},
                    {"type":"mrkdwn","verbatim":true,"text":"*Action*\naction&lt;&amp;&gt;"},
                    {"type":"mrkdwn","verbatim":true,"text":"*Value*\nvalue&lt;&amp;&gt;"},
                    {"type":"mrkdwn","verbatim":true,"text":"*Old value*\nold&lt;&amp;&gt;"},
                    {"type":"mrkdwn","verbatim":true,"text":"*Result*\nresult&lt;&amp;&gt;"}
                ]},
                {"type":"actions","elements":[{"type":"button","action_id":"open_dashboard","text":{"type":"plain_text","text":"Open dashboard","emoji":true},"url":"https://factory-gpu.bearded-pompano.ts.net/ups"}]},
                {"type":"context","elements":[{"type":"mrkdwn","verbatim":true,"text":"`audit #1` · synthetic-host · Opened <!date^1709164800^{date_short_pretty} {time}|2024-02-29 00:00:00 UTC>"}]}
            ]}]
        })]
    );
    for (event, action, result, executed, status, title) in [
        (
            "guard-deny",
            None,
            "untrusted peer or identity",
            false,
            ("#9D7812", ":warning: Degraded"),
            "UPS control blocked an untrusted request",
        ),
        (
            "refuse",
            Some("test.quick"),
            "scheduled test requires one hour uptime",
            false,
            ("#9D7812", ":warning: Degraded"),
            "UPS didn't run a quick battery test",
        ),
        (
            "dispatch",
            Some("power.cycle"),
            "outcome unknown (dispatching)",
            false,
            ("#728894", ":grey_question: Unknown"),
            "UPS command outcome unknown: a power cycle of the factory",
        ),
        (
            "execute",
            Some("beeper.mute"),
            "executed: driver tracking SUCCESS",
            true,
            ("#728894", ":information_source: Info"),
            "UPS ran muting the beeper",
        ),
        (
            "dispatch",
            Some("power.cycle"),
            "FSD latch set; clean shutdown requested, physical completion unverified",
            false,
            ("#728894", ":information_source: Info"),
            "Factory power cycle requested",
        ),
        (
            "request",
            Some("test.quick"),
            "requested",
            false,
            ("#728894", ":information_source: Info"),
            "UPS control: a quick battery test",
        ),
        (
            "confirm",
            Some("ups.delay.start"),
            "confirmed; ID consumed",
            false,
            ("#728894", ":information_source: Info"),
            "UPS control: changing ups.delay.start",
        ),
    ] {
        h.control
            .store
            .append(
                factory_ups_control::store::Row {
                    event: event.into(),
                    action: action.map(str::to_owned),
                    result: result.into(),
                    executed,
                    ..row.clone()
                },
                true,
            )
            .await
            .unwrap();
        h.flush_notifications().await.unwrap();
        let post = h.posts().last().unwrap().clone();
        let (color, status) = status;
        assert_eq!(post["attachments"][0]["color"], color, "{event}: {result}");
        let text = post["text"].as_str().unwrap();
        assert!(
            text.starts_with(&format!("{status}: {title}. ")),
            "{event}: {text}"
        );
        assert!(text.chars().count() <= 150, "{event}: {text}");
        assert!(!text.contains("http"), "{event}: {text}");
    }
}

#[tokio::test]
async fn real_socket_guard_and_notification_throttle() {
    let h = Harness::new(uid() + 1).await;
    assert_eq!(
        h.request("/v1/state", Some("DGarbs51@github"), None)
            .await
            .0,
        403
    );
    assert_eq!(
        h.request(
            "/v1/actions",
            Some("DGarbs51@github"),
            Some(json!({"action":"power.cycle"}))
        )
        .await
        .0,
        403
    );
    h.flush_notifications().await.unwrap();
    assert_eq!(
        fs::read_to_string(h.dir.path().join("slack-posts.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(h.control.store.rows(20, i64::MAX).await.unwrap().len(), 2);
    assert!(h.received().is_empty());
    let h = Harness::new(uid()).await;
    assert_eq!(h.request("/v1/state", None, None).await.0, 403);
    assert_eq!(
        h.request("/v1/state", Some("other@github"), None).await.0,
        403
    );
    let (status, state) = h.request("/v1/state", Some("DGarbs51@github"), None).await;
    assert_eq!(status, 200);
    assert_eq!(state["login"], "DGarbs51@github");
    assert!(
        state["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "power.off_stay" && a["enabled"] == false)
    );
    for _ in 1..30 {
        assert_eq!(
            h.request("/v1/audit", Some("DGarbs51@github"), None)
                .await
                .0,
            200
        );
    }
    for (path, body) in [
        ("/v1/state", None),
        ("/v1/audit", None),
        ("/v1/actions", Some(json!({"action":"beeper.mute"}))),
        (
            "/v1/actions/1/confirm",
            Some(json!({"phrase":"confirm beeper.mute"})),
        ),
    ] {
        assert_eq!(h.request(path, Some("DGarbs51@github"), body).await.0, 429);
    }
}

#[tokio::test]
async fn service_self_check_is_audited_but_never_notifies() {
    // The installer and deploy probe send an allowed login as the service user.
    let h = Harness::build(uid() + 1, "synthetic-host", uid()).await;
    // Ten exceeds the eight-row budget, so a summary row could also alert.
    for _ in 0..10 {
        assert_eq!(
            h.request("/v1/state", Some("DGarbs51@github"), None)
                .await
                .0,
            403
        );
    }
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    h.flush_notifications().await.unwrap();
    h.flush_notifications().await.unwrap();
    let rows = h.control.store.rows(100, i64::MAX).await.unwrap();
    assert_eq!(rows.len(), 8);
    assert!(rows.iter().all(|r| r.event == "guard-deny"
        && r.login.as_deref() == Some("DGarbs51@github")
        && r.result == "untrusted peer or identity (service self-check)"));
    let queued: i64 = Connection::open(h.dir.path().join("audit.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM audit WHERE notify>0", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(queued, 0);
    assert!(
        fs::read_to_string(h.dir.path().join("slack-posts.jsonl"))
            .unwrap_or_default()
            .is_empty()
    );
    assert!(h.received().is_empty());

    // Any other untrusted peer claiming the same login is still an alert.
    let real = Harness::new(uid() + 1).await;
    assert_eq!(
        real.request("/v1/state", Some("DGarbs51@github"), None)
            .await
            .0,
        403
    );
    real.flush_notifications().await.unwrap();
    let posts = real.posts();
    assert_eq!(posts.len(), 1);
    let post = posts[0].to_string();
    assert!(
        post.contains("UPS control blocked an untrusted request"),
        "{post}"
    );
    assert!(post.contains("*Login*\\nDGarbs51@github"), "{post}");
    assert!(
        post.contains("*Result*\\nuntrusted peer or identity\""),
        "{post}"
    );
}

#[tokio::test]
async fn denial_flood_preserves_allowed_actions_and_aggregates_audit() {
    let h = Harness::new(uid()).await;
    let wrong_uid = Harness::new(uid() + 1).await;
    let mut flood = tokio::task::JoinSet::new();
    for i in 0..512 {
        let (target, login) = if i < 256 {
            (&h, "forged@github")
        } else {
            (&wrong_uid, "DGarbs51@github")
        };
        let (client, url) = (target.client.clone(), target.url.clone());
        flood.spawn(async move {
            client
                .get(format!("{url}/v1/state"))
                .header("Tailscale-User-Login", login)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        });
    }
    // Exercise allowed traffic while the denied requests are in flight.
    let (status, state) = h.request("/v1/state", Some("DGarbs51@github"), None).await;
    assert_eq!(status, 200, "{state}");
    let (status, pending) = h.prepare("test.quick", None).await;
    assert_eq!(status, 200, "{pending}");
    let (status, result) = h.confirm(&pending).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["executed"], true);
    while let Some(status) = flood.join_next().await {
        assert_eq!(status.unwrap(), 403);
    }
    assert_eq!(
        wrong_uid
            .control
            .store
            .rows(100, i64::MAX)
            .await
            .unwrap()
            .len(),
        8
    );
    let rows = h.control.store.rows(100, i64::MAX).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.event == "guard-deny").count(), 8);
    assert!(
        rows.iter().any(|r| r.event == "execute"
            && r.action.as_deref() == Some("test.quick")
            && r.executed)
    );

    // Advance only the monotonic audit window; no minute-long test sleep.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    h.flush_notifications().await.unwrap();
    h.flush_notifications().await.unwrap();
    let rows = h.control.store.rows(100, i64::MAX).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.event == "guard-deny").count(), 9);
    assert_eq!(
        rows.iter()
            .filter(
                |r| r.result == "suppressed 248 guard denials in preceding audit window"
                    && r.login.is_none()
            )
            .count(),
        1
    );
    assert_eq!(h.request("/v1/state", None, None).await.0, 403);
    assert_eq!(
        h.control
            .store
            .rows(100, i64::MAX)
            .await
            .unwrap()
            .iter()
            .filter(|r| r.event == "guard-deny")
            .count(),
        10
    );
    h.flush_notifications().await.unwrap();
    // Wall time has not advanced: samples and summary still share one Slack allowance.
    let posts = fs::read_to_string(h.dir.path().join("slack-posts.jsonl")).unwrap();
    assert_eq!(
        posts
            .lines()
            .filter(|line| line.contains("UPS control blocked an untrusted request"))
            .count(),
        1
    );
}

#[tokio::test]
async fn confirmation_owner_phrase_expiry_reuse_cooldown_and_credentials() {
    let h = Harness::new(uid()).await;
    let csrf = h
        .client
        .post(format!("{}/v1/actions", h.url))
        .header("Tailscale-User-Login", "DGarbs51@github")
        .header("Content-Type", "text/plain")
        .body(r#"{"action":"power.cycle"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(csrf.status().as_u16(), 409);
    let csrf = h
        .client
        .post(format!("{}/v1/actions", h.url))
        .header("Tailscale-User-Login", "DGarbs51@github")
        .header("Sec-Fetch-Site", "cross-site")
        .json(&json!({"action":"power.cycle"}))
        .send()
        .await
        .unwrap();
    assert_eq!(csrf.status().as_u16(), 409);
    assert!(h.received().is_empty());
    let (status, pending) = h.prepare("test.quick", None).await;
    assert_eq!(status, 200);
    let path = format!("/v1/actions/{}/confirm", pending["id"]);
    for (login, phrase) in [
        ("DGarbs51@github", "wrong"),
        ("metacometdave@github", "confirm test.quick"),
    ] {
        assert_eq!(
            h.request(&path, Some(login), Some(json!({"phrase":phrase})))
                .await
                .0,
            409
        );
    }
    assert_eq!(h.confirm(&pending).await.0, 200);
    assert_eq!(h.confirm(&pending).await.0, 409);
    assert_eq!(h.prepare("test.quick", None).await.0, 409);
    assert_eq!(
        h.received()
            .matches("INSTCMD cyberpower test.battery.start.quick")
            .count(),
        1
    );
    let (status, pending) = h.prepare("beeper.mute", None).await;
    assert_eq!(status, 200);
    h.sql("UPDATE confirmations SET expires_ms=1 WHERE action='beeper.mute'");
    assert_eq!(h.confirm(&pending).await.0, 409);
    let audit = h
        .request("/v1/audit?limit=100", Some("DGarbs51@github"), None)
        .await
        .1
        .to_string();
    let posts = fs::read_to_string(h.dir.path().join("slack-posts.jsonl")).unwrap();
    for secret in ["test-secret-nut-NEVER-LOG", "test-secret-slack-NEVER-LOG"] {
        assert!(
            !audit.contains(secret) && !posts.contains(secret) && !h.received().contains(secret)
        );
        for child in &h.children {
            assert!(
                !String::from_utf8_lossy(
                    &fs::read(format!("/proc/{}/cmdline", child.id())).unwrap()
                )
                .contains(secret)
            );
        }
    }
}

#[tokio::test]
async fn exact_allowlist_and_settings_boundaries() {
    for (name, value, expected) in [
        ("test.stop", None, "INSTCMD cyberpower test.battery.stop"),
        ("beeper.enable", None, "INSTCMD cyberpower beeper.enable"),
        ("beeper.disable", None, "INSTCMD cyberpower beeper.disable"),
        ("beeper.mute", None, "INSTCMD cyberpower beeper.mute"),
        ("shutdown.stop", None, "INSTCMD cyberpower shutdown.stop"),
        (
            "input.sensitivity",
            Some("high"),
            "SET VAR cyberpower input.sensitivity \"high\"",
        ),
        (
            "input.transfer.low",
            Some("90"),
            "SET VAR cyberpower input.transfer.low \"90\"",
        ),
        (
            "input.transfer.high",
            Some("140"),
            "SET VAR cyberpower input.transfer.high \"140\"",
        ),
        (
            "ups.delay.shutdown",
            Some("30"),
            "SET VAR cyberpower ups.delay.shutdown \"30\"",
        ),
        (
            "ups.delay.start",
            Some("0"),
            "SET VAR cyberpower ups.delay.start \"0\"",
        ),
    ] {
        let h = Harness::new(uid()).await;
        let (status, pending) = h.prepare(name, value).await;
        assert_eq!(status, 200, "{name}: {pending}");
        assert_eq!(h.confirm(&pending).await.0, 200, "{name}");
        assert!(h.received().lines().any(|l| l == expected), "{name}");
        if value.is_some() {
            let rows = h.control.store.rows(20, i64::MAX).await.unwrap();
            let executed = rows.iter().find(|r| r.event == "execute").unwrap();
            assert!(executed.old_value.is_some());
            assert_eq!(executed.value.as_deref(), value);
        }
    }
    let h = Harness::new(uid()).await;
    for forbidden in [
        "load.off",
        "load.on",
        "load.off.delay",
        "load.on.delay",
        "driver.killpower",
        "test.battery.start.deep",
        "driver.reload",
        "driver.reload-or-error",
        "driver.reload-or-exit",
        "shutdown.default",
        "shutdown.return",
        "shutdown.stayoff",
        "driver.flag.allow_killpower",
        "power.off_stay",
        "beeper.mute\nFSD cyberpower",
    ] {
        assert_eq!(h.prepare(forbidden, None).await.0, 409, "{forbidden}");
    }
    assert!(!h.received().contains("INSTCMD") && !h.received().contains("FSD"));
    let h = Harness::new(uid()).await;
    for (name, value) in [
        ("input.sensitivity", "extreme"),
        ("input.sensitivity", "high\"\nFSD cyberpower"),
        ("input.transfer.low", "89"),
        ("input.transfer.low", "106"),
        ("input.transfer.high", "129"),
        ("input.transfer.high", "141"),
        ("ups.delay.shutdown", "29"),
        ("ups.delay.shutdown", "601"),
        ("ups.delay.start", "-1"),
        ("ups.delay.start", "601"),
    ] {
        assert_eq!(h.prepare(name, Some(value)).await.0, 409, "{name}={value}");
    }
    fs::write(
        h.dir.path().join("ups-ranges.json"),
        r#"{"input.transfer.low":[[95,103]],"input.transfer.high":[[104,150]]}"#,
    )
    .unwrap();
    let (_, state) = h.request("/v1/state", Some("DGarbs51@github"), None).await;
    assert_eq!(
        state["settings"]["input.transfer.low"]["range_source"],
        "upsd"
    );
    assert_eq!(h.prepare("input.transfer.low", Some("94")).await.0, 409);
    assert_eq!(h.prepare("input.transfer.low", Some("95")).await.0, 200);
    assert_eq!(h.prepare("input.transfer.low", Some("103")).await.0, 200);
    assert_eq!(h.prepare("input.transfer.low", Some("104")).await.0, 409);
    h.fixture(json!({"input.transfer.low":"104"}));
    assert_eq!(h.prepare("input.transfer.high", Some("104")).await.0, 409);
    assert_eq!(h.prepare("input.transfer.high", Some("105")).await.0, 200);
    assert_eq!(h.prepare("input.transfer.high", Some("150")).await.0, 200);
    assert_eq!(h.prepare("input.transfer.high", Some("151")).await.0, 409);
}

#[tokio::test]
async fn power_preflight_rechecked_and_pending_survives_restart() {
    let h = Harness::new(uid()).await;
    for status in ["OB DISCHRG", "OL LB", "OB DISCHRG LB"] {
        fs::write(h.dir.path().join("ups-status"), status).unwrap();
        assert_eq!(h.prepare("power.cycle", None).await.0, 409);
    }
    fs::write(h.dir.path().join("ups-status"), "OL").unwrap();
    let pending = h.prepare("power.cycle", None).await.1;
    assert_eq!(pending["confirm_phrase"], "power-cycle synthetic-host");
    fs::write(h.dir.path().join("ups-status"), "OB DISCHRG").unwrap();
    assert_eq!(h.confirm(&pending).await.0, 409);
    assert!(!h.received().contains("FSD"));
    fs::write(h.dir.path().join("ups-status"), "OL").unwrap();
    let pending = h.prepare("power.cycle", None).await.1;
    let (status, result) = h.confirm(&pending).await;
    assert_eq!(status, 200, "{result}");
    assert!(
        result["expected_downtime"]
            .as_str()
            .unwrap()
            .contains("5–15")
    );
    assert_eq!(result["executed"], false);
    assert_eq!(result["tracking_status"], "FSD_SET");
    assert_eq!(
        h.posts().last().unwrap()["attachments"][0]["color"],
        "#728894"
    );
    assert_eq!(
        h.received()
            .lines()
            .filter(|l| *l == "FSD cyberpower")
            .count(),
        1
    );
    assert_eq!(h.prepare("power.cycle", None).await.0, 409);
    h.sql("UPDATE audit SET ts_ms=1 WHERE action='power.cycle' AND attempted=1");
    assert!(
        h.prepare("power.cycle", None).await.1["error"]
            .as_str()
            .unwrap()
            .contains("pending")
    );
    // A separate pool simulates another process/restart; reservation is not memory-only.
    let reopened = Store::open(h.dir.path().join("audit.db"), false)
        .await
        .unwrap();
    assert!(
        reopened
            .rows(100, i64::MAX)
            .await
            .unwrap()
            .iter()
            .any(|r| r.action.as_deref() == Some("power.cycle")
                && r.attempted
                && !r.executed
                && r.boot_id == "test-boot")
    );
    reopened.0.close().await.unwrap();
}

#[tokio::test]
async fn quick_and_scheduled_tests_accept_only_known_idle_results() {
    for result in [
        "Done and passed",
        "Done and warning",
        "DONE AND ERROR",
        "Aborted",
        "nO TeSt InItIaTeD",
    ] {
        // Independent instances avoid the successful API call's ten-minute cooldown.
        for scheduled in [false, true] {
            let h = Harness::new(uid()).await;
            h.fixture(json!({"ups.test.result":result}));
            if scheduled {
                assert!(h.selftest(3600.0).await.unwrap()["executed"] == true);
            } else {
                let (status, pending) = h.prepare("test.quick", None).await;
                assert_eq!(status, 200, "{result}: {pending}");
                assert_eq!(h.confirm(&pending).await.0, 200, "{result}");
            }
        }
    }
    let h = Harness::new(uid()).await;
    for result in [
        Some("Test scheduled"),
        Some("In progress"),
        Some("unknown"),
        Some("Done something else"),
        Some("No test mystery"),
        None,
    ] {
        h.fixture(json!({"ups.test.result":result}));
        assert_eq!(h.prepare("test.quick", None).await.0, 409, "{result:?}");
        assert!(h.selftest(3600.0).await.is_err(), "{result:?}");
    }
    assert!(!h.received().contains("INSTCMD"));
}

#[tokio::test]
async fn quick_and_scheduled_preflight_migrations_and_strict_schema() {
    let h = Harness::new(uid()).await;
    let no_spawn = SHIM_FORK_GATE.read().await;
    let action_lock = fs::File::create(h.dir.path().join("audit.action.lock")).unwrap();
    action_lock.try_lock().unwrap();
    // Already holding the fork gate for this deliberately contending lock.
    assert!(h.control.selftest(3600.0).await.is_err());
    let rows = h.control.store.rows(20, i64::MAX).await.unwrap();
    assert!(rows.iter().any(|r| r.event == "refuse"
        && r.login.as_deref() == Some("scheduled")
        && r.result.contains("another action is in progress")));
    assert!(
        fs::read_to_string(h.dir.path().join("slack-posts.jsonl"))
            .unwrap()
            .contains("another action is in progress")
    );
    drop(action_lock);
    drop(no_spawn);
    assert!(h.selftest(3599.99).await.is_err());
    for values in [
        json!({"battery.charge":"99"}),
        json!({"ups.test.result":"Test in progress"}),
        json!({"ups.test.result":"unknown"}),
        json!({"ups.status":"OL CHRG"}),
    ] {
        h.fixture(values);
        assert_eq!(h.prepare("test.quick", None).await.0, 409);
        assert!(h.selftest(3600.0).await.is_err());
    }
    h.fixture(json!({}));
    let r = h.selftest(3600.0).await;
    assert!(r.is_ok(), "{r:?}");
    assert!(h.selftest(3600.0).await.is_err());
    assert_eq!(
        h.received()
            .matches("INSTCMD cyberpower test.battery.start.quick")
            .count(),
        1
    );
    let db = Connection::open(h.dir.path().join("audit.db")).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    for table in ["audit", "confirmations"] {
        assert_eq!(
            db.query_row(
                "SELECT strict FROM pragma_table_list WHERE name=?",
                [table],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }
    assert!(
        db.execute(
            "INSERT INTO audit(ts_ms,event,result,boot_id) VALUES('bad','execute','ok','boot')",
            []
        )
        .is_err()
    );
    assert!(
        db.execute(
            "INSERT INTO audit(ts_ms,event,result,boot_id) VALUES(-1,'execute','ok','boot')",
            []
        )
        .is_err()
    );
    drop(db);
    h.server.abort();
    h.control.store.0.close().await.unwrap();
    let rerun = Store::open(h.dir.path().join("audit.db"), true)
        .await
        .unwrap();
    assert!(!rerun.rows(100, i64::MAX).await.unwrap().is_empty());
    rerun.0.close().await.unwrap();
    h.sql("PRAGMA user_version=2");
    assert!(
        Store::open(h.dir.path().join("audit.db"), true)
            .await
            .is_err()
    );
    assert!(
        Store::open(h.dir.path().join("audit.db"), false)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn tracking_success_failure_pending_timeout_and_plain_ok() {
    for (mode, http, expected, executed) in [
        ("SUCCESS", 200, "SUCCESS", true),
        ("FAILURE", 409, "FAILURE", false),
        ("PENDING", 202, "PENDING", false),
        ("PLAIN_OK", 409, "FAILURE", false),
    ] {
        let h = Harness::new(uid()).await;
        fs::write(h.dir.path().join("ups-tracking"), mode).unwrap();
        let (status, pending) = h.prepare("input.sensitivity", Some("high")).await;
        assert_eq!(status, 200);
        let started = std::time::Instant::now();
        let (status, response) = h.confirm(&pending).await;
        assert_eq!(status, http, "{mode}: {response}");
        assert_eq!(response["executed"], executed);
        assert_eq!(response["tracking_status"], expected);
        if mode == "PENDING" {
            assert!(started.elapsed() >= TRACKING_TIMEOUT);
        }
        let rows = h.control.store.rows(100, i64::MAX).await.unwrap();
        let row = rows.iter().find(|r| r.attempted).unwrap();
        assert_eq!(row.executed, executed);
        assert_eq!(row.event, if executed { "execute" } else { "refuse" });
        assert_eq!(row.tracking_status.as_deref(), Some(expected));
        assert!(row.result.contains(if executed {
            "executed:"
        } else {
            "not executed"
        }));
        let posts = fs::read_to_string(h.dir.path().join("slack-posts.jsonl")).unwrap();
        assert!(posts.contains(if executed {
            "driver tracking SUCCESS"
        } else {
            "not executed"
        }));
        assert_eq!(
            h.posts().last().unwrap()["attachments"][0]["color"],
            if executed { "#728894" } else { "#9D7812" },
            "{mode}"
        );
        let received = h.received();
        assert!(received.contains("SET TRACKING ON"));
        if mode != "PLAIN_OK" {
            assert!(received.contains("GET TRACKING "));
        }
        let state = h
            .request("/v1/state", Some("DGarbs51@github"), None)
            .await
            .1;
        assert_eq!(
            state["settings"]["input.sensitivity"]["value"],
            if executed { "high" } else { "normal" }
        );
        assert_eq!(h.confirm(&pending).await.0, 409);
        assert_eq!(
            h.received()
                .matches("SET VAR cyberpower input.sensitivity")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn build_info_prints_shared_identity_before_credentials_lock_or_socket() {
    // Spawns children: exclude calls holding file locks, like the shims.
    let _spawn = SHIM_FORK_GATE.write().await;
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("audit.db");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_factory-ups-control"))
            .env_clear()
            .current_dir(temp.path())
            .args(args)
            .output()
            .unwrap()
    };
    let listing = || {
        let mut names: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let db_arg = db.to_str().unwrap();
    // Port 1 is privileged: a daemon start would fail to bind, not print identity.
    for args in [
        &["--build-info"][..],
        &[
            "--build-info",
            "--db-path",
            db_arg,
            "--listen",
            "127.0.0.1:1",
        ],
        &["--build-info", "migrate"],
    ] {
        let output = run(args);
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout.clone()).unwrap();
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        let identity: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(identity, shared::build_info_json(""));
        let fields = identity.as_object().unwrap();
        let mut keys: Vec<_> = fields.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "built_at_ms",
                "git_dirty",
                "git_sha",
                "inputs_fingerprint",
                "version"
            ]
        );
        assert!(fields["version"].is_string() && fields["git_sha"].is_string());
        assert!(fields["git_dirty"].is_boolean() && fields["built_at_ms"].is_u64());
        assert_eq!(fields["inputs_fingerprint"], "");
        assert!(output.stderr.is_empty(), "{output:?}");
    }
    assert!(listing().is_empty(), "{:?}", listing());
    // Ordinary CLI: the flag is only recognised first; migrate still writes the DB.
    let output = run(&["migrate", "--build-info"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(listing().is_empty());
    let output = run(&["--db-path", db_arg, "migrate"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        listing().contains(&"audit.db".to_owned()),
        "{:?}",
        listing()
    );
}
