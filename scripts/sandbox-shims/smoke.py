#!/usr/bin/env python3
"""Exercise the public sandbox endpoints; print reviewable evidence as JSON."""
import json
from pathlib import Path
import sys
import time
import urllib.request

root = Path(__file__).resolve().parents[2]
ports = json.loads((root / ".sandbox/ports.json").read_text())
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def get(service, path):
    with opener.open(f"http://127.0.0.1:{ports[service]}{path}", timeout=60) as response:
        return json.load(response)


evidence = {"ports": ports}
for service, path in [("meter", "/meter/health"), ("factory-api", "/v1/health")]:
    evidence[service] = get(service, path)
    assert evidence[service]["status"] == "ok"
deadline = time.monotonic() + 120
while True:
    usage = get("factory-api", "/v1/llm/usage?range=30d")
    if (usage["totals"]["requests"] > 0 and len(usage["spend_avoided"]) == 2
            and all(spend["usd"] > 0 for spend in usage["spend_avoided"])):
        break
    assert time.monotonic() < deadline, f"meter ingestion did not produce positive spend avoided: {usage}"
    time.sleep(1)
timings = []
for _ in range(20):
    started = time.perf_counter()
    usage = get("factory-api", "/v1/llm/usage?range=30d")
    timings.append((time.perf_counter() - started) * 1000)
assert usage["totals"]["prompt_tokens"] > 0
assert usage["totals"]["output_tokens"] > 0
evidence.update(totals=usage["totals"], usage_p95_ms=sorted(timings)[18], usage_samples_ms=timings)
evidence["spend_avoided"] = usage["spend_avoided"]
assert all(spend["usd"] > 0 for spend in usage["spend_avoided"])
evidence["pricing"] = json.loads((root / ".sandbox/pricing-check.json").read_text())
gpu = get("factory-api", "/v1/gpu")
assert gpu["current"]["memory_used_mib"] == 9255
assert gpu["current"]["memory_total_mib"] == 12288
assert gpu["current"]["power_w"] == 135.5
evidence["gpu"] = gpu["current"]
# Host monitoring: the 30 s collector reads the fixture's /proc/pressure and times the
# fake Ollama's /api/tags; history is in factory-api memory.
deadline = time.monotonic() + 60
while (monitoring := get("factory-api", "/v1/devices/factory-gpu")["monitoring"]) is None:
    assert time.monotonic() < deadline, "no host monitoring collection"
    time.sleep(1)
assert monitoring["pressure"]["cpu"]["some"]["avg10"] == 1.25
assert monitoring["pressure"]["io"]["full"]["avg10"] == 0.75
assert monitoring["ollama"]["availability"] == "available", monitoring["ollama"]
assert monitoring["ollama"]["latency_ms"] > 0
assert [r["unit"] for r in monitoring["runners"]] == ["amp-runner.service", "factory-linux-runner.service"]
history = get("factory-api", "/v1/devices/factory-gpu/history?range=1h")
assert history["monitoring"] and history["monitoring"][-1]["cpu_some_avg10"] == 1.25
evidence["host_monitoring"] = {key: monitoring[key] for key in ("pressure", "ollama", "runners")}
# factory-kvm: the kvm helper ran once with the recorded kvmd answer instead of SSH.
deadline = time.monotonic() + 30
while (kvm := get("factory-api", "/v1/devices/factory-kvm"))["kvm"]["availability"] != "available":
    assert time.monotonic() < deadline, kvm["kvm"]
    time.sleep(1)
assert kvm["satellite"] and kvm["device"]["cpu"]["temperature"]["value"] == 41.868, kvm["device"]["cpu"]
assert kvm["kvm"]["platform"]["model"] == "v4mini" and "serial" not in json.dumps(kvm)
listed = {d["device_id"]: d for d in get("factory-api", "/v1/devices")["devices"]}
assert listed["factory-kvm"]["satellite"] and not listed["factory-gpu"]["satellite"], listed
kvm_history = get("factory-api", "/v1/devices/factory-kvm/history?range=1h")
assert kvm_history["kvm"][-1]["cpu_temp_c"] == 41.868 and kvm_history["points"], kvm_history
evidence["kvm"] = {"view": kvm["kvm"], "health": kvm["device"]["health"], "listed": listed["factory-kvm"]}
# Extended fields come from meter's in-memory store, filled by the shim's full query.
details = gpu["details"]
assert details["status"]["nvidia_smi"] == "ok"
assert details["current"]["power_limit_w"] == 170
assert details["current"]["pstate"] == 2
assert details["current"]["decoder_percent"] is None
assert details["current"]["clock_event_reasons"] == ["sw_power_cap"]
assert details["processes"] == [{"pid": 4242, "process_name": "/usr/local/bin/ollama", "used_memory_mib": 9120}]
evidence["gpu_details"] = details["current"]
with opener.open(f"http://127.0.0.1:{ports['factory-api']}/v1/stream", timeout=45) as response:
    deadline = time.monotonic() + 90
    event = ""
    while time.monotonic() < deadline:
        line = response.readline().decode().strip()
        if line.startswith("event:"):
            event = line.partition(":")[2].strip()
        if line.startswith("data:") and event == "llm.request":
            evidence["sse"] = json.loads(line.partition(":")[2])
            break
    else:
        raise AssertionError("No llm.request SSE event")
if "--kiosk" in sys.argv:
    with opener.open(f"http://127.0.0.1:{ports['factory-api']}/", timeout=5) as response:
        html = response.read().decode()
        assert '<div id="root">' in html and '/assets/' in html
        evidence["kiosk_index_bytes"] = len(html.encode())
evidence["isolation"] = json.loads((root / ".sandbox/isolation.json").read_text())
print(json.dumps(evidence, indent=2))
