#!/usr/bin/env python3
"""factory-console watchdog for factory-gpu (MET-150). Python stdlib only.

factory-api evaluates every other alert, but it runs on factory-gpu and cannot
report that node going down. A systemd timer runs this once a minute: after
five consecutive failed health checks it posts "GPU server is unreachable" to
Slack, and on the next success it posts a recovery threaded under that alert.
Recovery replies and resolved parent updates retry independently from persisted
outboxes. State survives runs in $FACTORY_WATCHDOG_STATE. The bot token comes from the
systemd credential `slack-bot-token`; without it the watchdog only logs. Never
print the token.
"""

import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

DASHBOARD_URL = "https://factory-gpu.bearded-pompano.ts.net"
DEFAULTS = {
    "FACTORY_WATCHDOG_HEALTH_URL": DASHBOARD_URL + "/v1/health",
    "FACTORY_WATCHDOG_STATE": "/var/lib/factory-watchdog/state.json",
    "FACTORY_WATCHDOG_THRESHOLD": "5",
    "FACTORY_ALERTS_CHANNEL": "C0C9N9HCRG8",
    "FACTORY_ALERTS_SLACK_URL": "https://slack.com/api",
}
# Direct connections only: a proxy must not see the token or mask an outage.
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def log(message):
    print(message, flush=True)


def setting(env, name):
    return env.get(name) or DEFAULTS[name]


def read_token(env):
    directory = env.get("CREDENTIALS_DIRECTORY")
    if not directory:
        return None
    try:
        token = (Path(directory) / "slack-bot-token").read_text().strip()
    except OSError:
        return None
    if not token or len(token) > 512 or any(c.isspace() or not c.isprintable() for c in token):
        return None
    return token


def clock_synchronized():
    """True/False from timedatectl; None when unknown (then failures still count)."""
    try:
        result = subprocess.run(["timedatectl", "show", "-p", "NTPSynchronized", "--value"],
                                capture_output=True, text=True, timeout=5, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return {"yes": True, "no": False}.get(result.stdout.strip())


def check_health(url):
    try:
        with OPENER.open(urllib.request.Request(url, headers={"Accept": "application/json"}),
                         timeout=10) as response:
            response.read(65536)
            return True, f"HTTP {response.status}"
    except urllib.error.HTTPError as error:
        error.close()
        return False, f"HTTP {error.code}"
    except Exception as error:  # noqa: BLE001 - any failure means unreachable.
        reason = getattr(error, "reason", error)
        return False, " ".join(str(reason).split())[:160] or type(error).__name__


def escape(value):
    return str(value).replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


PIKVM_URL = "https://factory-kvm.bearded-pompano.ts.net"
FALLBACK_URL = "https://factory-ci-fallback.metacomet.workers.dev/status"
KEY = "watchdog:factory-gpu"
NODE = "factory-gpu"
TITLE = "GPU server is unreachable"
IMPACT = ("CI Linux jobs, local LLM requests and factory-api alerts fail until it's back; "
          "the fallback moves CI to GitHub after ~10 min.")
NEXT = "Usually a power or network blip. Check the PiKVM if it's not back in 10 min."
RECOVERED = "The GPU server answers health checks again, and factory-api alerts resume."
# The dashboard runs on factory-gpu, so the buttons open what still works without it.
BUTTONS = [("Open PiKVM", "open_pikvm", PIKVM_URL),
           ("Fallback status", "open_status", FALLBACK_URL)]
# Status: (emoji, word, color), docs/alerts.md "Status and colors".
STATUS = {"down": (":red_circle:", "Down", "#D94E35"),
          "degraded": (":warning:", "Degraded", "#9D7812"),
          "healthy": (":white_check_mark:", "Healthy", "#418D3B"),
          "info": (":information_source:", "Info", "#728894")}
FALLBACK_TARGET, FALLBACK_MAX, FIELD_MAX = 120, 150, 120


def shorten(text, limit):
    """One line of at most `limit` characters, cut at a word with "..."; before escaping."""
    text = " ".join(str(text).split())
    if len(text) <= limit:
        return text
    cut = text[:limit - 3]
    space = cut.rfind(" ")
    if space > len(cut) // 2:
        cut = cut[:space]
    return cut.rstrip(",;:. ") + "..."


def elapsed(ms):
    minutes = max(ms, 0) // 60000
    hours, rest = divmod(minutes, 60)
    if not hours:
        return f"{rest} min" if rest else "under 1 min"
    return f"{hours} h {rest} min" if rest else f"{hours} h"


def slack_date(ms):
    seconds = ms // 1000
    utc = time.strftime("%Y-%m-%d %H:%M:%S UTC", time.gmtime(seconds))
    return f"<!date^{seconds}^{{date_short_pretty}} {{time}}|{utc}>"


def fallback(status, subject, detail):
    """One plain notification line led by the status: the detail or its first clause
    within 120 characters, then within 150, else the detail shortened within 150."""
    emoji, word, _ = STATUS[status]
    plain = lambda text: str(text).replace("`", "").replace("*", "")  # noqa: E731
    lead = f"{emoji} {word}: "
    text = lead + shorten(plain(subject), FALLBACK_MAX - len(lead) - 1).rstrip(".") + "."
    detail = shorten(plain(detail), FALLBACK_MAX)
    clause = detail.split("; ", 1)[0] + "." if "; " in detail else ""
    room = FALLBACK_MAX - len(text) - 1
    fits = [c for limit in (FALLBACK_TARGET, FALLBACK_MAX) for c in (detail, clause)
            if c and len(text) + 1 + len(c) <= limit]
    if fits:
        text += " " + fits[0]
    elif detail and room >= 40:
        text += " " + shorten(detail, room)
    return escape(text)


def section(text):
    return {"type": "section", "text": {"type": "mrkdwn", "verbatim": True, "text": text}}


def fields_block(fields, heading=None):
    """At most 6 fields; an int value is a time in ms, shown as a Slack date."""
    block = {"type": "section", "fields": [
        {"type": "mrkdwn", "verbatim": True, "text": f"*{escape(label)}*\n"
         + (slack_date(value) if isinstance(value, int) else escape(shorten(value, FIELD_MAX)))}
        for label, value in fields[:6]]}
    if heading:
        block["text"] = {"type": "mrkdwn", "verbatim": True, "text": heading}
    return [block] if fields else []


def actions_block(buttons):
    return [{"type": "actions", "elements": [
        {"type": "button", "action_id": action_id,
         "text": {"type": "plain_text", "text": label, "emoji": True}, "url": url}
        for label, action_id, url in buttons[:3]]}] if buttons else []


def context(key, *times):
    text = f"`{escape(key)}` · {NODE}" + "".join(
        f" · {label} {slack_date(ms)}" for label, ms in times)
    return {"type": "context", "elements": [{"type": "mrkdwn", "verbatim": True, "text": text}]}


def envelope(status, text, blocks):
    return {"text": text, "attachments": [{"color": STATUS[status][2], "blocks": blocks}],
            "unfurl_links": False, "unfurl_media": False}


def title_block(status, title):
    emoji, word, _ = STATUS[status]
    return section(f"{emoji} *{word} · {escape(title)}*")


def opening(title, impact, next_step, fields, opened_ms, status, key=KEY, buttons=BUTTONS):
    """The shared Slack contract (docs/alerts.md): title, impact, next step, at most 6
    fields, at most 3 link buttons and the context line, in one colored attachment."""
    blocks = [title_block(status, title), section(escape(impact)),
              section(f"*Next:* {escape(next_step or 'Check the dashboard for updates.')}")]
    blocks += fields_block(fields) + actions_block(buttons)
    blocks.append(context(key, ("Opened", opened_ms)))
    return envelope(status, fallback(status, title, impact), blocks)


def resolved(title, fields, opened_ms, resolved_ms, duration, recovered, key=KEY,
             buttons=BUTTONS):
    """The parent edited in place: Healthy, the outcome, and the opening fields."""
    blocks = [title_block("healthy", f"Resolved: {title}"),
              section(escape(f"Back to normal after {duration}. {recovered}")
                      + "\n*Next:* Nothing to do.")]
    blocks += fields_block(fields, "*Details when the alert opened*") + actions_block(buttons)
    blocks.append(context(key, ("Opened", opened_ms), ("Resolved", resolved_ms)))
    return envelope("healthy", fallback("healthy", f"Back to normal after {duration}", recovered),
                    blocks)


def recovery(facts, resolved_ms, duration, recovered, key=KEY):
    """The threaded reply: the duration, what works again and recovery-only facts."""
    title = f"Back to normal after {duration}"
    blocks = [title_block("healthy", title), section(escape(recovered))]
    blocks += fields_block(facts)
    blocks.append(context(key, ("Resolved", resolved_ms)))
    return envelope("healthy", fallback("healthy", title, recovered), blocks)


def slack(env, token, method, body):
    """Return Slack's acknowledgement; callers persist it before another request."""
    request = urllib.request.Request(
        setting(env, "FACTORY_ALERTS_SLACK_URL").rstrip("/") + "/" + method,
        data=json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {token}",
                 "Content-Type": "application/json; charset=utf-8"},
        method="POST")
    try:
        with OPENER.open(request, timeout=10) as response:
            reply = json.load(response)
    except urllib.error.HTTPError as error:
        error.close()
        raise RuntimeError(f"Slack HTTP {error.code}") from None
    except (OSError, ValueError) as error:
        raise RuntimeError(f"Slack request failed: {type(error).__name__}") from None
    if reply.get("ok") is not True or not isinstance(reply.get("ts"), str):
        raise RuntimeError(f"Slack error: {reply.get('error', 'unknown error')}")
    return reply


def load_state(path):
    try:
        state = json.loads(path.read_text())
        if isinstance(state, dict) and isinstance(state.get("failures"), int):
            return state
        log(f"Ignoring malformed state in {path}")
    except FileNotFoundError:
        pass
    except (OSError, ValueError) as error:
        log(f"Ignoring unreadable state in {path}: {type(error).__name__}")
    return {"failures": 0, "open": None}


def save_state(path, state):
    with tempfile.NamedTemporaryFile("w", dir=path.parent, prefix=".state.", delete=False) as out:
        json.dump(state, out, indent=2)
        out.write("\n")
        out.flush()
        os.fsync(out.fileno())
        temporary = out.name
    os.chmod(temporary, 0o600)
    os.replace(temporary, path)


def retry_ready(item, now_ms):
    return now_ms >= item.get("next_attempt_ms", 0)


def failed(item, now_ms):
    item["attempts"] = item.get("attempts", 0) + 1
    item["next_attempt_ms"] = now_ms + min(30_000 * 2 ** min(item["attempts"] - 1, 5), 900_000)


def deliver_outbox(env, token, state, path, now_ms):
    if token is None:
        return
    for key, method in [("replies", "chat.postMessage"), ("updates", "chat.update")]:
        for item in list(state.get(key, [])):
            if item.get("attempts", 0) >= 12 or not retry_ready(item, now_ms):
                continue
            try:
                slack(env, token, method, item["body"])
                state[key].remove(item)
            except RuntimeError as error:
                failed(item, now_ms)
                log(f"Slack {key} failed (attempt {item['attempts']}/12): {error}")
            save_state(path, state)


def run(env=None, now_ms=None, clock=clock_synchronized):
    env = os.environ if env is None else env
    now_ms = int(time.time() * 1000) if now_ms is None else now_ms
    path = Path(setting(env, "FACTORY_WATCHDOG_STATE"))
    threshold = int(setting(env, "FACTORY_WATCHDOG_THRESHOLD"))
    url = setting(env, "FACTORY_WATCHDOG_HEALTH_URL")
    token = read_token(env)
    state = load_state(path)
    ok, detail = check_health(url)
    opened = state.get("open")
    if opened:
        # Older state stored neither the channel nor the opening field snapshot.
        opened.setdefault("channel", setting(env, "FACTORY_ALERTS_CHANNEL"))
        opened.setdefault("fields", [("Failed checks", str(state["failures"])),
                                     ("Checked from", "factory-console"),
                                     ("Detail", opened["detail"])])
    if ok:
        if state["failures"]:
            log(f"factory-gpu reachable again after {state['failures']} failed checks ({detail})")
        state["failures"] = 0
        if opened:
            if not opened.get("ts"):
                log("Alert cleared; it was never posted, so no recovery is posted")
            else:
                duration = elapsed(now_ms - opened["opened_at_ms"])
                reply = recovery([("Health check", detail)], now_ms, duration, RECOVERED)
                reply.update(channel=opened["channel"], thread_ts=opened["ts"])
                update = resolved(TITLE, opened["fields"], opened["opened_at_ms"], now_ms,
                                  duration, RECOVERED)
                update.update(channel=opened["channel"], ts=opened["ts"])
                state.setdefault("replies", []).append({"body": reply})
                state.setdefault("updates", []).append({"body": update})
            state["open"] = None
    elif clock() is False:
        # TLS fails when this node's own clock is wrong at boot (MET-99): not factory-gpu's fault.
        log(f"Health check failed ({detail}) but the local clock is unsynchronized; not counted")
    else:
        state["failures"] += 1
        log(f"Health check failed ({state['failures']}/{threshold}): {detail}")
        if state["failures"] >= threshold and not opened:
            # Checks run once a minute, so the first failure was (failures - 1) min ago.
            since = now_ms - (state["failures"] - 1) * 60_000
            opened = state["open"] = {
                "opened_at_ms": now_ms, "since_ms": since, "ts": None, "detail": detail,
                "channel": setting(env, "FACTORY_ALERTS_CHANNEL"),
                "fields": [("Since", since), ("Failed checks", str(state["failures"])),
                           ("Checked from", "factory-console"), ("Detail", detail)]}
        if opened and not opened.get("ts") and retry_ready(opened, now_ms):
            if token is None:
                log("No Slack token; alert not posted")
            else:
                body = opening(TITLE, IMPACT, NEXT, opened["fields"], opened["opened_at_ms"],
                               "down")
                body["channel"] = opened["channel"]
                save_state(path, state)
                try:
                    result = slack(env, token, "chat.postMessage", body)
                    opened["ts"] = result["ts"]
                    opened["channel"] = result.get("channel", opened["channel"])
                    save_state(path, state)
                    log("Posted unreachable alert")
                except RuntimeError as error:
                    failed(opened, now_ms)
                    log(f"Alert post failed; will retry next run: {error}")
    save_state(path, state)
    deliver_outbox(env, token, state, path, now_ms)
    return 0


def test_alert(env=None):
    env = os.environ if env is None else env
    token = read_token(env)
    if token is None:
        log("No Slack token in $CREDENTIALS_DIRECTORY/slack-bot-token")
        return 1
    now_ms = int(time.time() * 1000)
    title = "factory-watchdog alert test"
    fields = [("Sent from", "factory-console")]
    done = "The test finished; nothing was wrong."
    body = opening(title, "A test from factory-console; nothing is wrong.", "Nothing to do.",
                   fields, now_ms, "info", key="test")
    body["channel"] = setting(env, "FACTORY_ALERTS_CHANNEL")
    result = slack(env, token, "chat.postMessage", body)
    channel = result.get("channel", body["channel"])
    reply = recovery([], now_ms, elapsed(0), done, key="test")
    reply.update(channel=channel, thread_ts=result["ts"])
    slack(env, token, "chat.postMessage", reply)
    update = resolved(title, fields, now_ms, now_ms, elapsed(0), done, key="test")
    update.update(channel=channel, ts=result["ts"])
    slack(env, token, "chat.update", update)
    log(f"Posted test alert ts={result['ts']} with a threaded reply and parent update")
    return 0


if __name__ == "__main__":
    if sys.argv[1:] == ["--test-alert"]:
        sys.exit(test_alert())
    if sys.argv[1:]:
        sys.exit("Usage: factory-watchdog.py [--test-alert]")
    sys.exit(run())
