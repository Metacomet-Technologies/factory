# Factory alerts

Factory problems post to Slack `#factory-alerts` (`C0C9N9HCRG8`) as the
`factoryalerts` bot (scope `chat:write`). Decisions are in MET-76; the
[message contract](#slack-message-contract) sets how every message reads.

- **factory-api** on factory-gpu evaluates every 30 s and posts one message per
  alert key when it opens. When it clears, a recovery reply goes in the thread
  of the original message (`thread_ts`), and the parent is updated to resolved.
  Nothing is reposted while an alert is open.
- **factory-watchdog** on factory-console checks
  `https://factory-gpu.bearded-pompano.ts.net/v1/health` every 60 s, because
  factory-api cannot report its own node going down.
- `GET /v1/alerts` lists active alerts and the last 20 cleared ones, so the kiosk
  can show them too.

## Slack message contract

Factory-api alerts, the console watchdog and UPS control audit notices share one
layout, Design Studio's Factory Alerts design. Devon's rule applies to every
message: the plain-English meaning and what to do come first, technical detail one
step deeper. The catalog lives in `factory-api/src/alert_messages.rs`; the watchdog
and `ups-control` render the same layout themselves. The Slack app's name and icon
are in [docs/brand/slack](brand/slack/README.md).

### Status and colors

Every message shows a color, an emoji and a status word together, using the
dashboard's words. Critical alerts are **Down**, warnings **Degraded** and confirmed
recoveries **Healthy**. Alerts about missing or old readings say so instead, so stale
data is never shown as a live fault or as Healthy: `ups:comms_lost` is **Unknown**;
`deploy:stale`, `meter:sync`, `network:speedtest_failing` and every `…:telemetry`
key are **Stale**. Info alerts, the unclean-shutdown notice, test messages and UPS
audit notices are **Info** ([UPS audit statuses](ups.md#ups-control-slack-severity)).

| Status | Title prefix | Attachment color |
| --- | --- | --- |
| Down | `:red_circle: *Down · …*` | `#D94E35` |
| Degraded | `:warning: *Degraded · …*` | `#9D7812` |
| Healthy (after recovery) | `:white_check_mark: *Healthy · …*` | `#418D3B` |
| Stale reading | `:clock3: *Stale · …*` | `#728894` |
| No reading | `:grey_question: *Unknown · …*` | `#728894` |
| One-shot information | `:information_source: *Info · …*` | `#728894` |

One attachment color shows for every viewer, so these are Slack-only blends of the
dashboard's light and dark status colors that reach at least 3:1 on both white
(`#FFFFFF`) and dark Slack (`#1A1D21`). The dashboard palette is unchanged. The app
icon's blue `#3154D5` is brand only and never a status color.

### Opening

Each payload has the top-level `text`, exactly one attachment with `color` and
`blocks`, and `unfurl_links: false` and `unfurl_media: false`. There are no
top-level blocks and no legacy attachment text, fields, pretext or `fallback`.
Every `mrkdwn` object sets `verbatim: true`. An opening's blocks, in order:

1. **Title section.** The emoji, then the bold status word and what is wrong in plain
   words: `:red_circle: *Down · GPU server is offline*`, not `node:factory-gpu`.
   A Down alert that takes out the whole factory (`network:lan_down`,
   `network:wan_down`) uses a `header` block instead, with the same text in plain
   text and no asterisks, when it is at most 60 characters.
2. **Impact section.** One sentence: what is affected ("CI Linux jobs and local LLM
   requests will fail until it's back…").
3. **Next section.** `*Next:*` and one action, or "Check the dashboard for updates."
   when there is none. A next step never tells anyone to reboot factory-gpu, change
   ACLs or purge backups; where a reboot would help it says that it is Devon's call.
4. **Fields section.** At most 6 facts, each `*Label*\nvalue`. Openings start with
   `Since`, a Slack date for when the condition began (the opening time minus the
   key's debounce, such as 5 min for a node), then the facts parsed from the summary:
   current value, threshold, the failing job or commit. A parent that covers grouped
   alerts adds `Also affected`. Omitted when there are no facts.
5. **Actions.** At most 3 link [buttons](#buttons). Omitted when there are none.
6. **Context.** `` `alert key` · affected node · Opened <date> ``.

Optional blocks are left out rather than sent empty. Dynamic values are shortened to
one line at a word boundary with "..." before escaping (titles at 80 characters,
field values at 120), so an escaped entity, link or date is never cut.

### Notification fallback

The top-level `text` is one line: emoji, status word, subject and the impact, such as
`:red_circle: Down: GPU server is offline. CI Linux jobs and local LLM requests will
fail until it's back.` It takes the whole impact sentence, or its first clause, when
the line stays within 120 characters, then within 150, and otherwise the sentence
shortened to fit 150. It has no markup, URL, alert key or mention. The unclean-shutdown
notice uses `:information_source: Info:` and the exact transition
[below](#unclean-shutdown-notice-met-217). Updating a parent replaces its `text` too.

Slack hides the top-level `text` when blocks are present, but the blocks here sit
in an attachment. Devon's approved test message confirms whether the fallback also
shows above the attachment; if it does, the design moves the same line into the
attachment's `fallback` field.

Dynamic text escapes `&`, `<` and `>` as `&amp;`, `&lt;` and `&gt;`. Only our own
Slack dates use `<…>`: `<!date^<seconds>^{date_short_pretty} {time}|<YYYY-MM-DD HH:MM:SS UTC>>`,
in Unix **seconds**. Slack shows the viewer's local time; the fallback names UTC.
Nothing uses `@here`, `@channel` or `@everyone`.

### Buttons

Buttons only open links: there is no interactivity, so the bot keeps its single
`chat:write` scope. Each label is fixed and used once per message, which keeps each
`action_id` unique. They show in this order, at most 3:

| Label | `action_id` | Opens |
| --- | --- | --- |
| Open dashboard | `open_dashboard` | the most specific dashboard page on `https://factory-gpu.bearded-pompano.ts.net` |
| GitHub run | `open_github_run` | the stuck job, or the failing commit's checks |
| GitHub commit, GitHub Actions, GitHub runners | `open_github_commit`, `open_github_actions`, `open_github_runners` | the commit, the repository's or main's Actions runs, the organization's runners |
| Fallback status | `open_status` | `https://factory-ci-fallback.metacomet.workers.dev/status` |
| Open PiKVM | `open_pikvm` | `https://factory-kvm.bearded-pompano.ts.net` |
| Tailscale machines | `open_tailscale_machines` | the Tailscale admin machine list |

There is no factory status page, so there is no status page button.

| Alert | Buttons |
| --- | --- |
| `node:factory-gpu`, watchdog | PiKVM, fallback status (factory-api's alert adds Tailscale machines). The dashboard runs on factory-gpu, so there is no dashboard button. |
| Other `node:<name>` | the machine's device page, Tailscale machines |
| `service:` | `/llm` for meter and Ollama, otherwise the machine's device page |
| `gpu:`, `kernel:`, `systemd:`, factory-gpu `devices:` | `/devices/factory-gpu`; `gpu:unavailable` and `gpu:xid` add the PiKVM |
| Remote `devices:<id>:` | that device page; factory-kvm adds the PiKVM |
| `ci:stuck_queue` | `/ci`, the stuck job, that repository's Actions page |
| `ci:fallback_active`, `ci:fallback_check` | `/ci`, fallback status, GitHub runners |
| `ci:linux_slots` | `/ci`, GitHub runners, fallback status |
| `ci:mac_offline` | `/ci`, GitHub runners |
| `deploy:failed`, `deploy:main_red` | `/devices/factory-gpu`, the commit's checks, the commit |
| `deploy:stale` | `/devices/factory-gpu`, main's Actions runs |
| `ups:`, UPS audit, unclean shutdown | `/ups` |
| `network:` | `/network` |
| `meter:sync`, `pricing:`, `retention:` | `/llm` |
| Everything else | `/devices/factory-gpu`, or `/` when nothing is more specific |

Job and commit links come from the signal when the alert opens and are saved with
it (`links` in `alerts.json`), because summaries do not carry them. Links saved by
an older binary keep working under the new labels.

### Recovery

An alert resolves only after fresh data confirms recovery; missing data keeps it
open ([state rules](#state-and-configuration)). When a non-info alert clears:

1. A **threaded reply** (`chat.postMessage` with the parent's `ts` as `thread_ts`,
   never broadcast) in Healthy green: `:white_check_mark: *Healthy · Back to normal
   after 12 min*`, one sentence saying what works again, optional recovery-only
   fields (the UPS's lowest charge and runtime), and the context
   `` `key` · node · Resolved <date> ``. No buttons.
2. The **parent is edited in place** (`chat.update` with `ts`, replacing `text` and
   the whole attachment) to Healthy: `:white_check_mark: *Healthy · Resolved: <title>*`,
   then `Back to normal after 12 min. <what works again>` and `*Next:* Nothing to do.`,
   then the original fields under the section text `*Details when the alert opened*`
   so old readings are not mistaken for current ones, the same buttons, and the
   context `` `key` · node · Opened <date> · Resolved <date> ``.

Durations read "under 1 min", "12 min", "1 h" or "1 h 5 min", never "0 min", and
run from when the alert opened to the confirmed recovery (from the start of a UPS
outage). Info alerts have no reply: a satellite's notice is edited to Healthy, and a
pricing notice to `:information_source: *Info · Confirmed: <model>*`. UPS control
audit notices and the unclean-shutdown notice are one-shot and never edited. A deploy's
own forged-identity check of UPS control is audited but never posted
([UPS control identity](ups.md#control-identity-is-checked-independently-of-factory-api)).

The reply and the update are separate persisted deliveries; a failed update does not
replay an accepted reply. A parent is never deleted or replaced, and the same open key
never posts again. After it resolves, a new occurrence gets a new parent.

### Grouped alerts

When a parent alert is open, its children are not posted on their own. The parent
lists their titles as `Also affected` when it opens, and its resolved update keeps
them under the opening details. A child already posted is left alone;
one still open when its parent clears is posted then. Both stay in `GET /v1/alerts`
and on the dashboard the whole time.

| Child | Parent |
| --- | --- |
| `service:<node>/…`, remote `devices:<node>:…` | `node:<node>` |
| `meter:sync`, `retention:meter` | `service:factory-gpu/meter-http` |
| `network:speedtest_failing`, `network:throughput_low`, `ci:fallback_check` | any of `network:lan_down`, `network:wan_down`, `network:dns_down` |
| `ci:linux_slots` | `ci:fallback_active` |
| `ci:mac_offline` | `node:factory-mac` |

### Noise decisions

Alerts post only when Devon should act or know; everything else is on the dashboard.
There is no daily digest or other recurring post.

- `deploy:main_red` opens only after main has stayed red for 30 min (a green
  check restarts the timer; the timer restarts with factory-api). Of the 8 times
  main went red between 24 Oct 2026 and 1 Jan 2027, 6 were fixed forward within
  20 min and would have been noise; the other 2 stayed red for 2 hours and 7 days,
  and still alert.
- Grouping (above) keeps one outage to one message.
- Kept as decided before: GPU alerts are only Xid, `nvidia-smi` failing or the GPU
  missing, sustained hardware slowdown and temperature; FileVault off on factory-mac
  is intentional and never read; black-mac being offline is never an alert; a
  satellite being off is one Info notice with no recovery reply; CI failures
  and offline runners outside the `ci:` keys are display only.

### Previews

[Block Kit Builder](https://app.slack.com/block-kit-builder) previews of four
representative openings and the UPS alert's resolved parent and recovery reply (sign
in to Slack to open them). They are generated from the golden payloads and the
watchdog, with the top-level `text` left out because the builder rejects it:

- [GPU server unreachable (watchdog)](https://app.slack.com/block-kit-builder/#%7B%22attachments%22%3A%5B%7B%22color%22%3A%22%23D94E35%22%2C%22blocks%22%3A%5B%7B%22type%22%3A%22section%22%2C%22text%22%3A%7B%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%2C%22text%22%3A%22%3Ared_circle%3A%20%2ADown%20%C2%B7%20GPU%20server%20is%20unreachable%2A%22%7D%7D%2C%7B%22type%22%3A%22section%22%2C%22text%22%3A%7B%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%2C%22text%22%3A%22CI%20Linux%20jobs%2C%20local%20LLM%20requests%20and%20factory-api%20alerts%20fail%20until%20it%27s%20back%3B%20the%20fallback%20moves%20CI%20to%20GitHub%20after%20~10%20min.%22%7D%7D%2C%7B%22type%22%3A%22section%22%2C%22text%22%3A%7B%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%2C%22text%22%3A%22%2ANext%3A%2A%20Usually%20a%20power%20or%20network%20blip.%20Check%20the%20PiKVM%20if%20it%27s%20not%20back%20in%2010%20min.%22%7D%7D%2C%7B%22type%22%3A%22section%22%2C%22fields%22%3A%5B%7B%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%2C%22text%22%3A%22%2ASince%2A%5Cn%3C%21date%5E1791899760%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2013%3A56%3A00%20UTC%3E%22%7D%2C%7B%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%2C%22text%22%3A%22%2AFailed%20checks%2A%5Cn5%22%7D%2C%7B%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%2C%22text%22%3A%22%2AChecked%20from%2A%5Cnfactory-console%22%7D%2C%7B%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%2C%22text%22%3A%22%2ADetail%2A%5Cntimed%20out%22%7D%5D%7D%2C%7B%22type%22%3A%22actions%22%2C%22elements%22%3A%5B%7B%22type%22%3A%22button%22%2C%22action_id%22%3A%22open_pikvm%22%2C%22text%22%3A%7B%22type%22%3A%22plain_text%22%2C%22text%22%3A%22Open%20PiKVM%22%2C%22emoji%22%3Atrue%7D%2C%22url%22%3A%22https%3A%2F%2Ffactory-kvm.bearded-pompano.ts.net%22%7D%2C%7B%22type%22%3A%22button%22%2C%22action_id%22%3A%22open_status%22%2C%22text%22%3A%7B%22type%22%3A%22plain_text%22%2C%22text%22%3A%22Fallback%20status%22%2C%22emoji%22%3Atrue%7D%2C%22url%22%3A%22https%3A%2F%2Ffactory-ci-fallback.metacomet.workers.dev%2Fstatus%22%7D%5D%7D%2C%7B%22type%22%3A%22context%22%2C%22elements%22%3A%5B%7B%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%2C%22text%22%3A%22%60watchdog%3Afactory-gpu%60%20%C2%B7%20factory-gpu%20%C2%B7%20Opened%20%3C%21date%5E1791900000%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A00%3A00%20UTC%3E%22%7D%5D%7D%5D%7D%5D%7D)
- [CI fallback active](https://app.slack.com/block-kit-builder/#%7B%22attachments%22%3A%5B%7B%22blocks%22%3A%5B%7B%22text%22%3A%7B%22text%22%3A%22%3Awarning%3A%20%2ADegraded%20%C2%B7%20CI%20moved%20to%20GitHub-hosted%20runners%2A%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22text%22%3A%7B%22text%22%3A%22No%20factory%20Linux%20runner%20was%20online%2C%20so%20Linux%20jobs%20run%20on%20GitHub%20%28slower%2C%20billed%20minutes%29%20until%20the%20GPU%20server%27s%20runners%20return.%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22text%22%3A%7B%22text%22%3A%22%2ANext%3A%2A%20Bring%20the%20runners%20on%20the%20GPU%20server%20back%3B%20CI%20switches%20back%20by%20itself.%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22fields%22%3A%5B%7B%22text%22%3A%22%2ASince%2A%5Cn%3C%21date%5E1791900000%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A00%3A00%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ARepositories%20moved%2A%5Cn3%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22section%22%7D%2C%7B%22elements%22%3A%5B%7B%22action_id%22%3A%22open_dashboard%22%2C%22text%22%3A%7B%22emoji%22%3Atrue%2C%22text%22%3A%22Open%20dashboard%22%2C%22type%22%3A%22plain_text%22%7D%2C%22type%22%3A%22button%22%2C%22url%22%3A%22https%3A%2F%2Ffactory-gpu.bearded-pompano.ts.net%2Fci%22%7D%2C%7B%22action_id%22%3A%22open_status%22%2C%22text%22%3A%7B%22emoji%22%3Atrue%2C%22text%22%3A%22Fallback%20status%22%2C%22type%22%3A%22plain_text%22%7D%2C%22type%22%3A%22button%22%2C%22url%22%3A%22https%3A%2F%2Ffactory-ci-fallback.metacomet.workers.dev%2Fstatus%22%7D%2C%7B%22action_id%22%3A%22open_github_runners%22%2C%22text%22%3A%7B%22emoji%22%3Atrue%2C%22text%22%3A%22GitHub%20runners%22%2C%22type%22%3A%22plain_text%22%7D%2C%22type%22%3A%22button%22%2C%22url%22%3A%22https%3A%2F%2Fgithub.com%2Forganizations%2FMetacomet-Technologies%2Fsettings%2Factions%2Frunners%22%7D%5D%2C%22type%22%3A%22actions%22%7D%2C%7B%22elements%22%3A%5B%7B%22text%22%3A%22%60ci%3Afallback_active%60%20%C2%B7%20factory-gpu%20%C2%B7%20Opened%20%3C%21date%5E1791900000%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A00%3A00%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22context%22%7D%5D%2C%22color%22%3A%22%239D7812%22%7D%5D%7D)
- [Deploy failed](https://app.slack.com/block-kit-builder/#%7B%22attachments%22%3A%5B%7B%22blocks%22%3A%5B%7B%22text%22%3A%7B%22text%22%3A%22%3Awarning%3A%20%2ADegraded%20%C2%B7%20Deploy%20failed%20and%20was%20rolled%20back%2A%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22text%22%3A%7B%22text%22%3A%22The%20GPU%20server%20keeps%20running%20the%20previous%20build%3B%20it%20retries%20with%20the%20next%20commit%20on%20main.%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22text%22%3A%7B%22text%22%3A%22%2ANext%3A%2A%20Read%20the%20failing%20probe%20below%20and%20push%20a%20fix%20to%20main.%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22fields%22%3A%5B%7B%22text%22%3A%22%2ASince%2A%5Cn%3C%21date%5E1791900000%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A00%3A00%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ACommit%2A%5Cndef5678%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ARolled%20back%2A%5Cnfactory-api%2C%20kiosk%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ADetail%2A%5Cnhealth%20check%20failed%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22section%22%7D%2C%7B%22elements%22%3A%5B%7B%22action_id%22%3A%22open_dashboard%22%2C%22text%22%3A%7B%22emoji%22%3Atrue%2C%22text%22%3A%22Open%20dashboard%22%2C%22type%22%3A%22plain_text%22%7D%2C%22type%22%3A%22button%22%2C%22url%22%3A%22https%3A%2F%2Ffactory-gpu.bearded-pompano.ts.net%2Fdevices%2Ffactory-gpu%22%7D%2C%7B%22action_id%22%3A%22open_github_run%22%2C%22text%22%3A%7B%22emoji%22%3Atrue%2C%22text%22%3A%22GitHub%20run%22%2C%22type%22%3A%22plain_text%22%7D%2C%22type%22%3A%22button%22%2C%22url%22%3A%22https%3A%2F%2Fgithub.com%2FMetacomet-Technologies%2Ffactory%2Fcommit%2Fdef5678ffffffffffffffffffffffffffffffffff%2Fchecks%22%7D%2C%7B%22action_id%22%3A%22open_github_commit%22%2C%22text%22%3A%7B%22emoji%22%3Atrue%2C%22text%22%3A%22GitHub%20commit%22%2C%22type%22%3A%22plain_text%22%7D%2C%22type%22%3A%22button%22%2C%22url%22%3A%22https%3A%2F%2Fgithub.com%2FMetacomet-Technologies%2Ffactory%2Fcommit%2Fdef5678ffffffffffffffffffffffffffffffffff%22%7D%5D%2C%22type%22%3A%22actions%22%7D%2C%7B%22elements%22%3A%5B%7B%22text%22%3A%22%60deploy%3Afailed%60%20%C2%B7%20factory-gpu%20%C2%B7%20Opened%20%3C%21date%5E1791900000%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A00%3A00%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22context%22%7D%5D%2C%22color%22%3A%22%239D7812%22%7D%5D%7D)
- [UPS on battery](https://app.slack.com/block-kit-builder/#%7B%22attachments%22%3A%5B%7B%22blocks%22%3A%5B%7B%22text%22%3A%7B%22text%22%3A%22%3Awarning%3A%20%2ADegraded%20%C2%B7%20Power%20is%20out%3A%20UPS%20is%20on%20battery%2A%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22text%22%3A%7B%22text%22%3A%22The%20factory%20runs%20on%20battery%20and%20shuts%20down%20cleanly%20when%20the%20charge%20or%20runtime%20reaches%20its%20limit.%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22text%22%3A%7B%22text%22%3A%22%2ANext%3A%2A%20Nothing%20to%20do%20if%20power%20returns%20soon.%20If%20only%20the%20factory%20lost%20power%2C%20check%20the%20breaker.%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22fields%22%3A%5B%7B%22text%22%3A%22%2ASince%2A%5Cn%3C%21date%5E1791899970%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2013%3A59%3A30%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ACharge%2A%5Cn48%25%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ARuntime%2A%5CnAbout%2010%20min%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ALoad%2A%5Cn144%20W%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2AInput%2A%5Cn121%20V%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2AShuts%20down%20at%2A%5Cn10%25%20or%20120%20s%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22section%22%7D%2C%7B%22elements%22%3A%5B%7B%22action_id%22%3A%22open_dashboard%22%2C%22text%22%3A%7B%22emoji%22%3Atrue%2C%22text%22%3A%22Open%20dashboard%22%2C%22type%22%3A%22plain_text%22%7D%2C%22type%22%3A%22button%22%2C%22url%22%3A%22https%3A%2F%2Ffactory-gpu.bearded-pompano.ts.net%2Fups%22%7D%5D%2C%22type%22%3A%22actions%22%7D%2C%7B%22elements%22%3A%5B%7B%22text%22%3A%22%60ups%3Aon_battery%60%20%C2%B7%20factory-gpu%20%C2%B7%20Opened%20%3C%21date%5E1791900000%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A00%3A00%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22context%22%7D%5D%2C%22color%22%3A%22%239D7812%22%7D%5D%7D)
- [UPS on battery, resolved parent](https://app.slack.com/block-kit-builder/#%7B%22attachments%22%3A%5B%7B%22blocks%22%3A%5B%7B%22text%22%3A%7B%22text%22%3A%22%3Awhite_check_mark%3A%20%2AHealthy%20%C2%B7%20Resolved%3A%20Power%20is%20out%3A%20UPS%20is%20on%20battery%2A%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22text%22%3A%7B%22text%22%3A%22Back%20to%20normal%20after%2012%20min.%20The%20UPS%20is%20back%20on%20utility%20power%20and%20charging.%5Cn%2ANext%3A%2A%20Nothing%20to%20do.%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22fields%22%3A%5B%7B%22text%22%3A%22%2ASince%2A%5Cn%3C%21date%5E1791899970%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2013%3A59%3A30%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ACharge%2A%5Cn48%25%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ARuntime%2A%5CnAbout%2010%20min%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ALoad%2A%5Cn144%20W%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2AInput%2A%5Cn121%20V%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2AShuts%20down%20at%2A%5Cn10%25%20or%20120%20s%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22text%22%3A%7B%22text%22%3A%22%2ADetails%20when%20the%20alert%20opened%2A%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22elements%22%3A%5B%7B%22action_id%22%3A%22open_dashboard%22%2C%22text%22%3A%7B%22emoji%22%3Atrue%2C%22text%22%3A%22Open%20dashboard%22%2C%22type%22%3A%22plain_text%22%7D%2C%22type%22%3A%22button%22%2C%22url%22%3A%22https%3A%2F%2Ffactory-gpu.bearded-pompano.ts.net%2Fups%22%7D%5D%2C%22type%22%3A%22actions%22%7D%2C%7B%22elements%22%3A%5B%7B%22text%22%3A%22%60ups%3Aon_battery%60%20%C2%B7%20factory-gpu%20%C2%B7%20Opened%20%3C%21date%5E1791900000%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A00%3A00%20UTC%3E%20%C2%B7%20Resolved%20%3C%21date%5E1791900720%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A12%3A00%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22context%22%7D%5D%2C%22color%22%3A%22%23418D3B%22%7D%5D%7D)
- [UPS on battery, recovery reply](https://app.slack.com/block-kit-builder/#%7B%22attachments%22%3A%5B%7B%22blocks%22%3A%5B%7B%22text%22%3A%7B%22text%22%3A%22%3Awhite_check_mark%3A%20%2AHealthy%20%C2%B7%20Back%20to%20normal%20after%2012%20min%2A%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22text%22%3A%7B%22text%22%3A%22The%20UPS%20is%20back%20on%20utility%20power%20and%20charging.%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%22type%22%3A%22section%22%7D%2C%7B%22fields%22%3A%5B%7B%22text%22%3A%22%2ALowest%20charge%2A%5Cn32%25%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%2C%7B%22text%22%3A%22%2ALowest%20runtime%2A%5CnAbout%207%20min%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22section%22%7D%2C%7B%22elements%22%3A%5B%7B%22text%22%3A%22%60ups%3Aon_battery%60%20%C2%B7%20factory-gpu%20%C2%B7%20Resolved%20%3C%21date%5E1791900720%5E%7Bdate_short_pretty%7D%20%7Btime%7D%7C2026-10-13%2014%3A12%3A00%20UTC%3E%22%2C%22type%22%3A%22mrkdwn%22%2C%22verbatim%22%3Atrue%7D%5D%2C%22type%22%3A%22context%22%7D%5D%2C%22color%22%3A%22%23418D3B%22%7D%5D%7D)

Rendered Slack appearance is confirmed only in `#factory-alerts` itself; payload
tests prove the JSON, not the layout Slack draws.

## Alerts

| Key | Opens when | Severity | Source |
| --- | --- | --- | --- |
| `node:<name>` | Tailscale reports the node offline for 5 min | critical | fleet collector (`tailscale status`) |
| `service:<node>/<service>` | the service fails 3 consecutive fleet checks (> 2) | warning | fleet collector |
| `gpu:temperature` | GPU 0 is above 85 °C for 2 min | critical | meter `/meter/gpu` sample (15 s) |
| `gpu:unavailable` | `nvidia-smi` has failed in every sample for 2 min and at least 4 samples in a row; the summary says whether the GPU is also gone from PCI; clears after 2 min of successful samples | critical | meter `/meter/gpu/details` sampler status and PCI presence |
| `gpu:hw_slowdown` | `hw_slowdown`, `hw_thermal_slowdown` or `hw_power_brake_slowdown` is active in every GPU 0 sample for 5 min; clears after 2 min without them | warning | meter `/meter/gpu/details/history` clock event reasons |
| `gpu:xid` | a new `NVRM: Xid` kernel log line appears in the current boot; summary gives the Xid code(s), the count and the newest line; clears after 30 min without a new Xid line | warning | `journalctl -k` (current boot) |
| `kernel:oom` | a new `Out of memory: Killed process` kernel line appears in the current boot; summary gives the count and the killed process; clears after 30 min without a new OOM line | warning | `journalctl -k` (current boot) |
| `kernel:hardware` | a new machine check, EDAC CE/UE, disk I/O error or uncorrected PCIe AER line appears in the current boot; clears after 30 min without a new one | critical | `journalctl -k` (current boot) |
| `systemd:failed:<unit>` | the unit has been `failed` for 1 min; clears after 2 min not failed | warning | `systemctl list-units --state=failed` (host collector, 30 s) |
| `systemd:restart_loop:<unit>` | systemd restarted the service automatically 3 or more times in 15 min (`NRestarts`); clears once 15 min pass without an automatic restart | warning | `systemctl show` `NRestarts` |
| `devices:fan:<name>` | a factory-gpu fan that has reported above 0 rpm reads 0 rpm or is missing in 2 consecutive slow samples; clears after 2 spinning samples | warning | `/sys/class/hwmon` fans (5 min slow sample) |
| `devices:fs:<id>:filling` | 3 consecutive slow samples project the filesystem full within 24 h from a sustained 2 h growth trend while under 25 % is free; clears after 3 samples projecting 48 h or more, or without a sustained trend | warning | factory-gpu filesystem capacity (5 min slow sample) |
| `devices:factory-kvm:kvmd:temperature` | kvmd's `hw.health.temp.cpu` is 80 °C or more in 3 consecutive fresh samples (1 min apart); clears after 3 consecutive samples below 75 °C, so readings from 75 to 80 °C hold it open | warning | factory-kvm kvmd over SSH (`kvm.json`, 1 min) |
| `devices:factory-kvm:kvmd:throttling` | kvmd reports `undervoltage`, `freq_capped` or `throttled` with `now: true` in 3 consecutive fresh samples; clears after 3 consecutive samples with every `now` flag false | warning | factory-kvm kvmd over SSH (`kvm.json`, 1 min) |
| `devices:factory-mac:disk:low_free` | factory-mac's data volume (`/System/Volumes/Data`) is under 10 % free in every live sample for 10 min; clears after 10 min at 15 % or more | warning | factory-mac agent `macos.data_volume` (15 s) |
| `ci:stuck_queue` | a GitHub Actions job has been queued over 15 min while a matching self-hosted runner (labels, runner group repository and workflow access) is online and idle; clears when no job meets that | warning | `ci.json` (factory-ci.timer, 60 s) |
| `ci:linux_slots` | fewer than every factory-gpu Linux slot (`factory-linux-runner@N`) has had an online registration for 15 min; names the offline slots; clears when all are back. Offline registrations of old ephemeral names never count | warning | `ci.json` |
| `ci:mac_offline` | no Mac mini runner (`mac-mini*`) online for 15 min. black-mac, the overflow laptop, is never part of it: unregistered is its normal standby | warning | `ci.json` |
| `ci:fallback_active` | the [CI fallback](ci-fallback.md) Worker moved the managed repositories' Linux jobs to GitHub-hosted runners; clears when it flips back | warning | `ci.json` (the Worker's public `/status`) |
| `ci:fallback_check` | the Worker's last check errored or is over 15 min old (it checks every 5 min) | warning | `ci.json` (the Worker's public `/status`) |
| `deploy:main_red` | main's Linux CI has been red for 30 min | warning | `/var/lib/factory-autodeploy/status.json` |
| `deploy:failed` | an auto-deploy failed its probes and was rolled back | warning | the same status file |
| `deploy:stale` | auto-deploy has not checked main for 15 min | warning | the same status file |
| `meter:sync` | no successful meter sync for 5 min (10 cycles) | warning | factory-api meter sync |
| `pricing:<family>:<model>` | `pricing.changed`: a new reference model is pending | info | pricing DB |
| `backup:status` | status is unavailable/unreadable, a backup or off-site push failed, a pending marker is stuck for 2 h, local success is older than 26 h, or the off-site recovery point is older than 26 h | warning | `/var/lib/factory-backup-status/status.json` |
| `clock:ntp` | `timedatectl show -p NTPSynchronized --value` is `no` | warning | timedatectl |
| `network:lan_down` | the open network event is `Down { lan }` and started 2 min or more ago; clears when that event closes or changes | critical | `net_events` (network collector, 30 s) |
| `network:wan_down` | the same for `Down { wan }`, an ISP outage | critical | `net_events` |
| `network:dns_down` | the same for `Down { dns }` | critical | `net_events` |
| `network:throughput_low` | the 3 most recent `ok` speed tests are all below `--network-throughput-low-mbps` (250 Mb/s) in either direction, skipping failed and timed-out tests between them; clears when the newest `ok` test is at or above it both ways | warning | `net_speed_tests` |
| `network:speedtest_failing` | the 3 most recent speed tests all failed or timed out; clears on the next `ok` test | warning | `net_speed_tests` |
| `retention:api`, `retention:meter` | 365-day request retention has skipped or failed for 24 h (`skipped_since_ms`); clears on a run that is allowed to prune | warning | API `/v1/health` `retention`; meter `/meter/health` `maintenance.retention` |
| watchdog | factory-gpu health fails 5 consecutive minutes | critical | factory-console |

### GPU alerts

Each `gpu:` key is one alert at a time, posted once when it opens and resolved
in its thread. The GPU source is unavailable only when the temperature sample,
meter's GPU details and the kernel log are all unreadable; otherwise each key
holds its own open alert while its own input is unreadable or stale (older
than 2 min) and neither fires nor clears.

- `gpu:unavailable` counts meter's failing streak, which meter keeps per 15 s
  sample: the first failure time and the consecutive failures. It fires at 2 min
  and 4 samples, so one failed or slow `nvidia-smi` never pages. A success resets
  the streak. The summary starts with `GPU not present on PCI` when no NVIDIA
  display controller (vendor `0x10de`, class `0x03xxxx`) is listed under
  `/sys/bus/pci/devices` (fallen off the bus); otherwise it gives the
  `nvidia-smi` error and the PCI address the GPU is still at. It clears after
  2 min of continuous successful samples with the GPU present; any failure
  restarts that 2 min. A missing reading alone (meter down, stale sample) is
  not this alert.
- `gpu:hw_slowdown` reads meter's stored raw detail history (last hour). A run starts at the
  first sample of the newest stretch where every sample has a hardware slowdown
  bit; a sample without one, or a gap of more than 60 s between samples, ends
  it. It fires when the run is 5 min old, never on a blip. While open, a short
  clear spell or a new short run keeps it open; it clears after 2 min of
  samples without those bits. `sw_power_cap`, `sw_thermal_slowdown`,
  `gpu_idle`, `sync_boost`, `applications_clocks_setting` and
  `display_clock_setting` are chart only.
- `gpu:xid` reads `journalctl --dmesg --boot --output=json --grep=Xid` every
  30 s and keeps the `NVRM: Xid` lines (journald may split `NVRM` into
  `SYSLOG_IDENTIFIER`; it is put back). Each read continues after the last
  cursor it read, at most 200 lines at a time. The first read after deployment records a baseline: lines already in
  the journal never alert. Earlier boots are never read; after a reboot, every
  Xid line of the new boot is new, including lines logged before factory-api
  started. A line alerts once: the cursor and the newest line time are kept in
  `alerts.json`, so a restart does not repeat it. New lines while it is open
  keep it open without another post.

**Journal access.** `factory-api.service` runs with
`SupplementaryGroups=systemd-journal`, which lets it read the journal
(`journalctl -k`) and nothing else: no journal writes, no `/dev/kmsg`, no root.
`install-factory-api.sh` installs that unit from the repository, so the
auto-deploy timer applies it with the binary. Without the group, `journalctl`
shows only factory-api's own journal, and with `--grep` it says nothing about
that. So each read first asks for one kernel message of the current boot
without `--grep`; when none is visible the journal counts as unreadable (logged
once as `kernel Xid lines unreadable`) and `gpu:xid` holds instead of reporting
a false all-clear. meter, which serves the
tailnet on `0.0.0.0:11434`, gets no extra privilege.

### Host alerts

These keys watch factory-gpu itself and never fire for a remote device or a
satellite. Each opens once, posts no repeat while open, and posts a threaded
recovery only after its clear rule holds. An unreadable or stale input holds an
open alert instead of clearing it. Pressure (PSI), the journal error rate,
Ollama latency and runner states are chart only: see
[Host monitoring](devices.md#host-monitoring).

- `kernel:oom` and `kernel:hardware` share one kernel log read with `gpu:xid`
  (`journalctl --dmesg --boot --grep=…`, 30 s, at most 200 lines per read) and
  follow its baseline, cursor and reboot rules. A line counts as hardware when it
  is a machine check (`[Hardware Error]`, `Machine check events logged`), an
  EDAC correctable or uncorrectable error, a block or NVMe I/O error, medium
  error or controller timeout (loop, optical, floppy and zram devices excluded),
  or a non-fatal or fatal PCIe AER error. Corrected AER errors and boot banners
  such as `EDAC MC: Ver:` never count. Their cursor is saved separately in
  `alerts.json`.
- `systemd:failed:<unit>` skips `factory-linux-runner.service` (standby), units
  a `service:` alert already watches (the `unit` entries in
  `factory-api/config/services.toml`), and `factory-backup.service` and
  `factory-autodeploy.service`, which `backup:status` and the `deploy:` alerts
  cover. A read older than 2 min holds open alerts.
- Transient `systemd-run` units (named `run-*` with a description starting
  `[systemd-run]`, such as the CI runner's podman probes) are not host units:
  they are never listed as failed and never open `systemd:failed:<unit>` or
  `systemd:restart_loop:<unit>`. An alert already open for one clears.
- `systemd:restart_loop:<unit>` compares each service's `NRestarts` with the
  previous reads in a 15 min window. A lower count, as after a manual restart,
  resets the baseline. A stopped or manually restarted unit never counts.
- `devices:fan:<name>` remembers every fan that has ever reported a nonzero speed
  in `alerts.json`, so a restart keeps that list. Headers that have always read
  0 rpm (`fan1` and `fan3`…`fan10` on factory-gpu today) never alert. A malformed
  reading or an unreadable hwmon directory holds instead of counting.
- `devices:fs:<id>:filling` needs a growth trend at least 1 h long within the
  last 2 h, with at least two thirds of the 5 min intervals growing, so one
  large write that is then deleted never fires. The 25 % free guard keeps a
  mostly empty disk quiet. The space alerts at 85 % and 95 % still apply.

`backup:status` already opens when the R2 recovery point is older than 26 h,
the last push failed, or the `r2` entry is missing while R2 is configured. Its
summary now also says when the last successful push finished.

**Advisory flags, never paged.** `GET /v1/gpu` `details.flags` and the kiosk
verdict strip show `pstate_not_idle` when GPU 0 utilization has stayed at or
below 5 % for 5 min and every sample in the last 2 min of that stretch reports a
P-state above P8 (P0 to P7); P8 or deeper (P12) is fine. They show
`hw_slowdown` as soon as a hardware slowdown run is active, before the alert's
5 min. PCIe current versus max is shown, not flagged: the driver drops the link
to gen 1 when the bus is idle, so the comparison means something only under load.

### factory-kvm alerts

factory-kvm (the PiKVM) is a satellite. These two keys are its only alerts;
CPU, memory, platform and past flags are chart only, and its being off is the
fleet's one-time `node:factory-kvm` info notice. Each needs 3 consecutive fresh
kvmd readings, counted per helper snapshot, so the 30 s engine never counts one
snapshot twice. An unreachable or failing read, a snapshot older than 3 min, or
fleet reporting factory-kvm offline neither opens nor clears either alert:
open alerts hold, and a missing reading breaks a run, so recovery needs 3 real
readings. Details are in [devices.md](devices.md#phase-3-factory-kvm).

### factory-console platform alerts

factory-console is a satellite, so these six keys are warnings and its being
off is only the fleet's `node:factory-console` notice. They read the
`platform` block of the console's newest live sample
([devices-ingest.md](devices-ingest.md#platform-block)). Batch-backfilled
samples never reach them. While the console is offline, its sample is stale
(45 s), or a reading is not `available`, every open alert holds and nothing
opens or clears; a gap restarts a pending timer. The engine runs every 30 s,
so a hold can take up to 30 s longer than written. Slack titles name the
console, and the link opens `/devices/factory-console`.

| Key | Opens when | Clears when |
| --- | --- | --- |
| `devices:factory-console:battery:health_drop` | battery health (full ÷ design capacity) is 5 points or more under the stored baseline for 30 min | health is back within 3 points of the baseline for 30 min |
| `devices:factory-console:t2:drivers` | a T2 piece seen present before is missing for 30 s (3 samples): `t2bce_core`, `t2bce_vhci` or `applesmc` not live in `/sys/module`, no readable applesmc fan, no Apple keyboard, or no readable coretemp sensor | every piece is present again for 30 s |
| `devices:factory-console:cooling:fan_stopped` | an applesmc chassis fan reads 0 rpm while the CPU package is 70 °C or more for 45 s (4 samples); the amdgpu fan is never used | every applesmc fan spins for 45 s |
| `devices:factory-console:kernel:oom` | `oom_kill` in `/proc/vmstat` rises within a boot, or a new boot starts with kills; the first reading ever stored is only a baseline | 30 min pass without another kill |
| `devices:factory-console:systemd:failed:<unit>` | the unit is `failed` for 1 min; a disabled or masked unit is ignored | 2 min not failed |
| `devices:factory-console:kiosk:liveness` | for 2 min: the kiosk Chrome is not running, the internal panel is off (disconnected, disabled, DPMS not `On`, or backlight 0 or blanked), or factory-api has seen no dashboard fetch from the console for 5 min | 2 min with the browser running, the screen on and a fetch within 5 min |

The battery baseline starts at the first reading, rises with any higher
reading, and re-anchors to the current reading after 30 days when no alert is
open and the reading is within 5 points, so slow aging never alerts. A dashboard
fetch is any successful `GET /v1/...` or `/version.json` that Tailscale Serve
forwards from one of the console's tailnet addresses; factory-api records it
without probing anything. Until factory-api knows the console's address, the
fetch check is `unsupported` and the alert uses only the browser and screen.
The battery baseline, the T2 pieces seen present, and the OOM count and boot
live in the alert state file (`platform` per device), so a factory-api restart
neither re-alerts old kills nor forgets the baseline. Dashboard fetches are kept
in memory: after a restart the 5 min starts again from the restart.

### factory-mac alert

factory-mac (the Mac mini CI host) is a satellite. `devices:factory-mac:disk:low_free`
is its only alert; its being off is only the fleet's `node:factory-mac` notice.
It reads `macos.data_volume.free_percent` from the newest live sample
([devices-ingest.md](devices-ingest.md#macos-block)), free space in the APFS
container the data volume shares.

| Opens when | Clears when |
| --- | --- |
| under 10 % free in every live sample for 10 min | 15 % or more free for 10 min |

Readings from 10 % to 15 % hold the alert as it is, so a volume hovering at
10 % opens once and posts one recovery. Batch-backfilled samples never reach
it. While factory-mac is offline, its sample is stale (45 s), or the data
volume is not `available`, an open alert holds and nothing opens or clears; a
gap restarts a pending timer. CPU, memory and thermal pressure, filesystems,
clock skew, failed launchd jobs, crashes, updates, SSD, Time Machine, the
runner, DerivedData and simulators are chart only: the phase 1 device keys
(telemetry, CPU, memory, filesystem space) never fire for factory-mac. FileVault is
intentionally off on factory-mac (it must log in unattended after a power
loss); nothing reads or alerts on it. The
Slack title is "factory-mac low on disk space", and the link opens
`/devices/factory-mac`. The agent's offline cache cleanup uses the same 10 %
([devices-ingest.md](devices-ingest.md#offline-cache-cleanup)) and notifies
nobody.

### Unclean shutdown notice (MET-217)

Each drive's first `unsafe_shutdowns` observation records a baseline without
posting. A later increase queues one top-level message in `#factory-alerts`:

```text
factory-gpu: unclean shutdown recorded on <drive> (N → M)
```

The top-level fallback `text` is that exact string after `:information_source: Info: `.
The attachment uses the Info layout and links to `/ups`, where the power event
would show. This one-shot notice has no parent update and no thread reply.

`<drive>` is the existing stable drive ID, preferring WWN or serial over the
kernel name. Baselines and queued notices share `alerts.json`, so a normal
factory-api restart does not post the same increase again. A lower counter
resets that drive's baseline without posting. Missing counters leave baselines
unchanged. A replacement with a new ID gets a new baseline.

This notice has no recovery, does not become an active health condition, and
does not duplicate SMART failure, spare, or media-error alerts. No update,
service, or maintenance-freshness alerts are added.

The condition stays open until it is actually gone. A node offline for 3 min after
a restart, or a service with only one failed check after a restart, therefore
**keeps** an existing alert open rather than clearing it. Services on a node that
Tailscale reports offline are covered by the node alert. Info alerts (pricing)
clear with a `Confirmed:` parent update and no recovery reply once the pending
selection is confirmed.

Network alerts follow `net_events` and `net_speed_tests` (docs/network.md). The
2 minutes count from the stored event's start, not from an engine timer. A down
event younger than 2 min holds a down alert that is already open. A factory-api
restart during an outage closes the event as `restart`, and the first tick after
it is only degraded by loss, so the down alert clears and opens again 2 min after
the next down tick. A newest `ok` test that is still slow, or a newest test that
still failed, holds its open alert. A tailnet outage has no alert in v1.

Production note: measured upload runs 325 to 515 Mb/s (daily median) against ~920 Mb/s download, so the default is 250 Mb/s; at 500 the alert would have opened 36 times on a healthy link.

**Unavailable sources.** A source that cannot be read (missing file, permission
denied, `tailscale status` failing, a stale GPU sample, a timer that is not
installed) is normally logged once as `alert source unavailable` and never alerts. Its
open alerts are held until it is readable again, then they clear normally.

**Backup status is an exception.** The collector turns missing, unreadable,
malformed, empty, or oversized backup status into a `backup:status` failure.
It uses the same Slack notification, deduplication, and recovery path as backup
errors. `backup-state.py` keeps the private original and atomically publishes
a `root:factory-api 0640` copy at the path above. No backup permissions are widened.
Local freshness uses `last_success_ms`; the optional `r2` entry uses
`recovery_point_ms`, not the upload receipt time. Both thresholds are 26 hours,
matching the proposed daily RPO with schedule margin. Pending attempts do not
hide an expired recovery point. See [off-site monitoring](offsite-backups.md#monitoring)
for detection ownership, tests, and the independent off-house monitoring requirement.

## State and configuration

State lives in `/var/lib/factory-api/alerts.json` (0600, written atomically with
fsync + rename, in the service's `StateDirectory`). It holds open alerts with
their Slack `ts`, the last 20 cleared alerts, per-drive unsafe-shutdown baselines,
the kernel Xid read position (boot ID, journal cursor, newest line time and when
new Xid lines last arrived), the same position and last-seen times for the
`kernel:oom` and `kernel:hardware` lines (`kernel`), the fans that have
reported a nonzero speed (`fans`), and pending recovery replies, parent
updates, and shutdown notices. Both new fields are optional, so older files
still load.
It is not in SQLite (the cache DB is due for its MET-92
rebuild). An unreadable file is moved aside as `alerts.json.corrupt-<ms>`.

Recovery replies and parent updates retry independently, starting at 30 s and
doubling to a 15 min cap, with at most 12 attempts per delivery. The engine
attempts due replies before parent updates. The watchdog uses the same policy;
its timer checks due retries once per minute. Openings and shutdown notices keep retrying.
Every Slack result is saved before the next network request, so an accepted
reply is not replayed when an update fails or the process restarts.
If the state file cannot be written, delivery pauses until it can be saved;
alert evaluation and `GET /v1/alerts` continue. This also prevents a failed
acknowledgement write from allowing another Slack request in the same tick.

Existing `alerts.json` and watchdog state remain readable, including old queued
messages. MET-253 does not change SQLite schemas or the ambiguous acceptance
window: a Slack timeout, or a crash after Slack accepts a post but before its
acknowledgement is saved, can still cause a duplicate. Local state and Slack do
not share a transaction.
Pending condition timers (5 min offline, 2 min hot, the 2 min GPU recovery
holds) and consecutive-failure counts restart with the process. The
`gpu:unavailable` streak and `gpu:hw_slowdown` run come from meter and restart
with meter instead.

| Setting | Default |
| --- | --- |
| `$CREDENTIALS_DIRECTORY/slack-bot-token` | absent: alerts are evaluated and logged, never posted |
| `FACTORY_ALERTS_CHANNEL` / `--alerts-channel` | `C0C9N9HCRG8` |
| `FACTORY_ALERTS_SLACK_URL` / `--alerts-slack-url` | `https://slack.com/api` |
| `FACTORY_API_ALERTS_STATE` / `--alerts-state` | `/var/lib/factory-api/alerts.json` |
| `FACTORY_API_BACKUP_STATUS` / `--backup-status` | `/var/lib/factory-backup-status/status.json` |
| `FACTORY_API_NETWORK_THROUGHPUT_LOW_MBPS` / `--network-throughput-low-mbps` | `250` (1 to 100000) |

The token is never logged. Startup logs only `alerts: Slack token loaded; posting
enabled` or `alerts: Slack token absent; ...`.

The watchdog reads the same credential name and `FACTORY_ALERTS_CHANNEL` /
`FACTORY_ALERTS_SLACK_URL`, plus `FACTORY_WATCHDOG_HEALTH_URL`,
`FACTORY_WATCHDOG_STATE` (`/var/lib/factory-watchdog/state.json`) and
`FACTORY_WATCHDOG_THRESHOLD` (5). It does not count a failure while
factory-console's own clock is unsynchronized, because TLS then fails for
reasons unrelated to factory-gpu (MET-99).

## Install

The installers take the bot token **on stdin only** and store it as
`/etc/factory-alerts/slack-token` (root, 0600):

- `--node factory-gpu` adds
  `/etc/systemd/system/factory-api.service.d/50-factory-alerts.conf`
  (`LoadCredential=slack-bot-token:/etc/factory-alerts/slack-token`). It restarts
  factory-api only if the token or drop-in changed, then checks health and the
  `Slack token loaded` log line. The installed factory-api must already include
  MET-150. `install-factory-api.sh` and `rollback-factory-api.sh` accept this
  one drop-in, but only when it matches the repository copy.
- `--node factory-console` installs `factory-watchdog.py` in
  `/usr/local/lib/factory-alerts`, plus `factory-watchdog.service` (`DynamicUser`,
  `LoadCredential`) and `.timer`. It enables the timer and runs one check. A
  token change needs no restart.
- `--test-alert` (no stdin) posts one live test message, a resolved threaded
  reply, and a resolved parent update from that node through a transient unit
  using the same credential.

**Snapshots and restore.** Before changing anything, each install run saves a
root-only snapshot in `/var/backups/factory-alerts/<UTC time>.XXXXXX` (0700). It
holds the previous token copy (0600), the previous drop-in or watchdog files (or
markers that they were absent), and the previous factory-api or timer state. The
installer prints the snapshot path. If a later step fails, such as factory-api
not reporting the token as loaded or the first watchdog run failing, the
installer restores that snapshot automatically: the previous working token,
files and service state. A rerun that changes nothing takes no snapshot.
Snapshots are kept until removed by hand, and each one holds a copy of the token.

`rollback-alerts.sh --node <node> <snapshot>` restores the state saved before that
run. Rolling back a first-install snapshot, or running without a snapshot, removes
everything the installer adds. On factory-gpu, removal deletes the drop-in, then
the token, and restarts factory-api if it is running. On the console, removal
disables and removes the timer, service, script and state. The API's
`alerts.json` stays; without a token the engine only logs.

Pipe the token over plain `ssh -T`, a byte stream with no PTY, for example
`op read 'op://Factory/Factory Alerts Slack bot token/credential' | ssh -T "$FACTORY_USER@$FACTORY_GPU" 'sudo -n bash /home/agent/work/factory/deploy/alerts/install-alerts.sh --node factory-gpu'`.
Do not pipe it through `gpu-ssh` or `console-ssh`, whose `_factory_ready` step
can print or fail, and never put it in argv, an environment variable or a
staging file.

## Tests and sandbox check

- `cargo test -p factory-api --lib alerts` covers the engine with a fake clock and
  a fake Slack server. `slack_payloads_match_the_golden_file` renders the opening,
  reply and resolved update of every alert key into
  `factory-api/tests/fixtures/alerts/slack-payloads.jsonl`; after an intended copy
  change, rerun it with `UPDATE_SLACK_SNAPSHOTS=1` and review the diff. It also checks:
  - open, debounce and threaded recovery;
  - restart, missing token, unavailable source and retries;
  - every signal rule, including the host alerts: kernel lines alert once
    per new line, failed units skip standby and covered units, restart loops
    skip the standby runner, never-spinning fans stay quiet, and a fill trend needs three
    sustained samples under the free guard;
  - interrupted deliveries. One post is acknowledged and the next hangs, then the
    engine is aborted and restarted. The acknowledged opening or recovery is never
    reposted, and later recoveries still thread under the original `ts`. Each
    Slack result is persisted before the next network call.
- `cargo test -p factory-api --test deploy_alerts` runs
  `deploy/alerts/test-watchdog.py` and `deploy/alerts/test-install.py`. The first
  checks the watchdog against a fake health endpoint and a fake Slack server. The
  second checks the installers, snapshots, failed-update restore and rollback
  against a fake root, with synthetic tokens.

`scripts/sandbox` has no Slack hook. There factory-api runs without a token, so
alerts are evaluated and logged but never posted. To see payloads, give a local
sandbox run a namespace-local fake Slack. That means a synthetic
`CREDENTIALS_DIRECTORY` token plus `FACTORY_ALERTS_SLACK_URL` on the factory-api
command in `scripts/sandbox-shims/runtime.py`, as a temporary change you do not
commit. To force an alert, pause the fake Ollama with
`kill -STOP <host pid of target/release/fake-ollama>`. Killing it would stop the
whole sandbox. The `fake-ollama` service alert opens after three failed fleet
checks. Resume it with `kill -CONT` to get the threaded recovery, and compare
`GET /v1/alerts` before and after.
