#!/usr/bin/env python3
"""Paired TCP/KCP(fast)/Spate study over real tc netem on loopback.

Run only inside the isolated Linux benchmark VM. Every run starts a fresh
independent bench_echo_server process (spawned by the benchmark harness), resets
and configures the lo root qdisc, executes one cell under a hard timeout, and
removes the qdisc in finally. All runs, including failures and timeouts, are
retained in the structured JSON output and sidecar manifest.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import signal
import subprocess
import sys
import tempfile
import time

TRANSPORTS = ["tcp", "kcp", "spate"]
TC = "/usr/sbin/tc"
SUDO_TC = ["sudo", TC]
SEED = "42"

SCENARIOS = [
    {
        "name": "clean",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": [],
        "description": "no netem, 0% loss, 0ms delay",
    },
    {
        "name": "delay20",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "10ms"],
        "description": "delay 10ms per direction on lo, nominal RTT ~20ms",
    },
    {
        "name": "loss1",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["loss", "1%", "seed", SEED],
        "description": "per-packet loss 1% on lo in both directions",
    },
    {
        "name": "loss5",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["loss", "5%", "seed", SEED],
        "description": "per-packet loss 5% on lo in both directions",
    },
    {
        "name": "loss10",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["loss", "10%", "seed", SEED],
        "description": "per-packet loss 10% on lo in both directions",
    },
    {
        "name": "loss20",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["loss", "20%", "seed", SEED],
        "description": "per-packet loss 20% on lo in both directions",
    },
    {
        "name": "loss30",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["loss", "30%", "seed", SEED],
        "description": "per-packet loss 30% on lo in both directions",
    },
    {
        "name": "weaknet_jitter_loss5",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "10ms", "3ms", "loss", "5%", "seed", SEED],
        "description": "delay 10ms with 3ms jitter plus 5% loss",
    },
    {
        "name": "weaknet_reorder_dup_loss5",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": [
            "delay", "10ms", "2ms",
            "reorder", "25%", "50%",
            "duplicate", "2%",
            "loss", "5%", "seed", SEED,
        ],
        "description": "delay 10ms with 2ms jitter, reorder 25% 50%, duplicate 2%, loss 5%",
    },
    {
        "name": "clean_4k",
        "payload_bytes": 4096,
        "clients": [1, 16],
        "netem_args": [],
        "description": "no netem, 4096 B payload",
    },
    {
        "name": "loss5_4k",
        "payload_bytes": 4096,
        "clients": [1, 16],
        "netem_args": ["loss", "5%", "seed", SEED],
        "description": "per-packet loss 5% on lo, 4096 B payload",
    },
]


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def source_digest(root):
    paths = sorted((root / "src").rglob("*.rs")) + [root / "Cargo.toml", root / "Cargo.lock"]
    digest = hashlib.sha256()
    for path in paths:
        digest.update(str(path.relative_to(root)).encode() + b"\0" + path.read_bytes())
    return digest.hexdigest()


def read_text(path, default=None):
    try:
        return Path(path).read_text().strip()
    except OSError:
        return default


def environment_meta():
    meminfo = {}
    for line in read_text("/proc/meminfo", "").splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            meminfo[key] = value.strip()
    mem_total_kb = int(meminfo.get("MemTotal", "0 kB").split()[0])
    return {
        "os_release": read_text("/etc/os-release"),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "logical_cores": os.cpu_count(),
        "cgroup_cpu_max": read_text("/sys/fs/cgroup/cpu.max"),
        "memory_total_kb": mem_total_kb,
        "memory_total_bytes": mem_total_kb * 1024,
        "iproute2": subprocess.check_output([TC, "-V"], text=True).strip(),
        "tcp_congestion_control": read_text("/proc/sys/net/ipv4/tcp_congestion_control"),
        "tcp_sack": read_text("/proc/sys/net/ipv4/tcp_sack"),
        "network": "loopback lo only; root netem qdisc; no bandwidth cap; no host network",
    }


def tc_run(args, check=False):
    completed = subprocess.run(
        [*SUDO_TC, *args], capture_output=True, text=True, check=False
    )
    if check and completed.returncode != 0:
        raise RuntimeError(
            f"tc command failed ({completed.returncode}): {' '.join(SUDO_TC + args)}: "
            f"{completed.stderr.strip()}"
        )
    return completed


def reset_qdisc():
    return tc_run(["qdisc", "del", "dev", "lo", "root"], check=False)


def qdisc_show(stats=False):
    args = ["-s", "qdisc", "show", "dev", "lo"] if stats else ["qdisc", "show", "dev", "lo"]
    return tc_run(args, check=False).stdout.strip()


def cleanup_qdisc():
    reset_qdisc()
    shown = qdisc_show()
    if "netem" in shown:
        reset_qdisc()
        shown = qdisc_show()
    if "netem" in shown:
        raise RuntimeError(f"residual netem qdisc on lo: {shown}")
    return shown


def netem_command(scenario):
    if not scenario["netem_args"]:
        return []
    return [*SUDO_TC, "qdisc", "add", "dev", "lo", "root", "netem", "limit", "10000",
            *scenario["netem_args"]]


def apply_qdisc(scenario):
    reset_qdisc()
    command = netem_command(scenario)
    if command:
        completed = subprocess.run(command, capture_output=True, text=True, check=False)
        if completed.returncode != 0:
            raise RuntimeError(
                f"netem setup failed ({completed.returncode}): {' '.join(command)}: "
                f"{completed.stderr.strip()}"
            )
    return command


def validate_output(output, transport, clients, payload, exit_code, timed_out):
    if exit_code != 0 or timed_out or not isinstance(output, dict):
        return False
    results = output.get("results")
    if not isinstance(results, list) or len(results) != 1:
        return False
    result = results[0]
    outcomes = result.get("client_outcomes") or []
    return (
        output.get("meta", {}).get("transport") == transport
        and output.get("meta", {}).get("payload_bytes") == payload
        and result.get("model") == 1
        and result.get("clients") == clients
        and result.get("success") is True
        and result.get("requests", 0) > 0
        and result.get("requests") == result.get("responses")
        and result.get("server_stop_succeeded") is True
        and len(outcomes) == clients
        and all(
            client.get("exit") == "window_complete"
            and client.get("requests", 0) > 0
            and client.get("requests") == client.get("responses")
            for client in outcomes
        )
    )


def run_benchmark(args, scenario, transport, round_index, clients, temp_dir, counter):
    result_file = temp_dir / (
        f"{scenario['name']}-{transport}-r{round_index}-c{clients}-{counter}.json"
    )
    if result_file.exists():
        result_file.unlink()
    env = {key: value for key, value in os.environ.items() if not key.startswith("LYNN_BENCH_")}
    env["LYNN_BENCH_TRANSPORT"] = transport
    env["LYNN_BENCH_SERVER"] = str(args.server.resolve())
    if transport == "kcp":
        env["LYNN_BENCH_KCP_MODE"] = "fast"
    command = [
        str(args.benchmark.resolve()),
        "--model", "1",
        "--clients", str(clients),
        "--payload", str(scenario["payload_bytes"]),
        "--warmup", str(args.warmup),
        "--duration", str(args.duration),
        "--json", str(result_file.resolve()),
    ]
    apply_qdisc(scenario)
    started = time.time()
    timed_out = False
    launch_error = None
    stdout = ""
    stderr = ""
    code = 127
    qdisc_stats = ""
    cleanup_show = ""
    try:
        try:
            process = subprocess.Popen(
                command, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, start_new_session=True,
            )
        except OSError as error:
            launch_error = str(error)
        else:
            try:
                stdout, stderr = process.communicate(timeout=args.timeout)
                code = process.returncode
            except subprocess.TimeoutExpired:
                timed_out = True
                os.killpg(process.pid, signal.SIGKILL)
                stdout, stderr = process.communicate()
                code = 124
        ended = time.time()
        qdisc_stats = qdisc_show(stats=True)
    finally:
        cleanup_show = cleanup_qdisc()
    record = {
        "name": f"{scenario['name']}-{transport}-r{round_index}-c{clients}",
        "scenario": scenario["name"],
        "transport": transport,
        "round": round_index,
        "clients": clients,
        "payload_bytes": scenario["payload_bytes"],
        "netem_args": scenario["netem_args"],
        "netem_command": netem_command(scenario),
        "command": command,
        "started_unix": round(started, 3),
        "ended_unix": round(ended, 3),
        "elapsed_secs": round(ended - started, 3),
        "exit_code": code,
        "timed_out": timed_out,
        "loadavg_after": list(os.getloadavg()),
        "qdisc": qdisc_stats,
        "qdisc_after_cleanup": cleanup_show,
        "stdout": stdout,
        "stderr": stderr,
        "output": None,
        "valid": False,
    }
    if launch_error is not None:
        record["launch_error"] = launch_error
    if result_file.exists():
        try:
            output = json.loads(result_file.read_text())
            record["output"] = output
            record["valid"] = validate_output(
                output, transport, clients, scenario["payload_bytes"], code, timed_out
            )
            results = output.get("results")
            if isinstance(results, list) and results:
                result = results[0]
                record["requests"] = result.get("requests")
                record["responses"] = result.get("responses")
                record["throughput_rps"] = result.get("throughput_rps")
                record["latency"] = result.get("latency")
        except (OSError, ValueError) as error:
            record["result_error"] = str(error)
    else:
        record["result_error"] = "benchmark JSON output missing"
    if args.settle > 0:
        time.sleep(args.settle)
    return record


def crate_package_version(cargo_toml):
    in_package = False
    for line in cargo_toml.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[package]"
            continue
        if in_package and stripped.startswith("version"):
            _, _, val = stripped.partition("=")
            return val.strip().strip('"')
    return "unknown"


def locked_dep_version(cargo_lock, crate_name):
    target_line = f'name = "{crate_name}"'
    lines = cargo_lock.splitlines()
    for idx, line in enumerate(lines):
        if line.strip() == target_line:
            for follow in lines[idx + 1 : idx + 5]:
                stripped = follow.strip()
                if stripped.startswith("version"):
                    _, _, val = stripped.partition("=")
                    return val.strip().strip('"')
                if stripped.startswith("[["):
                    break
    return "unknown"


def build_meta(args, selected_scenarios):
    root = Path(__file__).resolve().parents[1]
    cargo_toml_text = (root / "Cargo.toml").read_text()
    cargo_lock_text = (root / "Cargo.lock").read_text()
    crate_version = crate_package_version(cargo_toml_text)
    spate_ver = locked_dep_version(cargo_lock_text, "spate-udp")
    kcp_ver = locked_dep_version(cargo_lock_text, "kcp-ovo")
    binaries = {
        "benchmark": {
            "path": str(args.benchmark.resolve()),
            "sha256": sha256(args.benchmark),
        },
        "server": {
            "path": str(args.server.resolve()),
            "sha256": sha256(args.server),
        },
    }
    return {
        "study": f"v{crate_version} arm64 TCP/KCP(fast)/Spate ({spate_ver}) tc netem paired study",
        "study_date": time.strftime("%Y-%m-%d", time.gmtime()),
        "source_commit": args.revision,
        "crate_version": crate_version,
        "spate_udp_version": spate_ver,
        "kcp_ovo_version": kcp_ver,
        "rustc": subprocess.check_output(["rustc", "-Vv"], text=True),
        "environment": environment_meta(),
        "binaries": binaries,
        "cargo_lock_sha256": sha256(root / "Cargo.lock"),
        "source_sha256": source_digest(root),
        "tool_sources_sha256": {
            name: sha256(root / name)
            for name in (
                "benches/spate_compare.py",
                "benches/benchmark.rs",
                "benches/support/model1.rs",
                "src/bin/bench_echo_server.rs",
            )
        },
        "conditions": {
            "model": 1,
            "transports": TRANSPORTS,
            "kcp": "fast: KcpConfig::default() nodelay=true/interval=10ms/fastresend=2/nocwnd=true; LYNN_BENCH_KCP_MODE=fast",
            "spate": f"SpateConfig::default() (spate-udp {spate_ver})",
            "rounds": args.rounds,
            "warmup_secs": args.warmup,
            "duration_secs": args.duration,
            "run_timeout_secs": args.timeout,
            "settle_secs": args.settle,
            "server": "fresh independent bench_echo_server process per run, spawned by benchmark harness; 4 Tokio workers; no LYNN_BENCH_LOGS",
            "order": "scenario -> clients -> round -> transport (tcp, kcp, spate); serial, no builds during measurement",
            "netem": (
                "single root netem qdisc on lo with limit 10000; it shapes every packet egressing lo, "
                "so delay 10ms adds 10ms per direction (nominal RTT ~20ms) and loss applies per packet "
                "to both request/response traffic and ACKs; seed 42 for loss scenarios; reset before "
                "every run and removed in finally"
            ),
            "accounting": (
                "requests counted after successful local enqueue by send start time in the measured "
                "window; responses counted independently with payload length/bytes checked; RTT "
                "quantiles include received replies only; 500ms drain is not a strict wall-clock "
                "deadline; qdisc stats cover setup/warmup/measurement; missing replies in a finite "
                "window are not proof of permanent protocol loss"
            ),
            "validity": (
                "exit_code == 0, not timed_out, benchmark success, requests == responses > 0, all "
                "clients window_complete with equal counts, server_stop_succeeded; all runs are "
                "retained regardless of validity"
            ),
        },
        "scenarios": selected_scenarios,
    }


def manifest_from(meta, runs, complete, final_qdisc):
    failures = {
        "nonzero_exit": sum(1 for run in runs if run["exit_code"] != 0),
        "timed_out": sum(1 for run in runs if run["timed_out"]),
        "missing_output": sum(1 for run in runs if run.get("output") is None),
        "invalid": sum(1 for run in runs if not run["valid"]),
    }
    return {
        "revision": meta["source_commit"],
        "binaries": meta["binaries"],
        "environment": meta["environment"],
        "conditions": meta["conditions"],
        "scenarios": meta["scenarios"],
        "expected_runs": meta["expected_runs"],
        "completed_runs": len(runs),
        "complete": complete,
        "failures": failures,
        "final_qdisc": final_qdisc,
        "runs": [
            {
                "name": run["name"],
                "scenario": run["scenario"],
                "transport": run["transport"],
                "round": run["round"],
                "clients": run["clients"],
                "payload_bytes": run["payload_bytes"],
                "exit_code": run["exit_code"],
                "timed_out": run["timed_out"],
                "elapsed_secs": run["elapsed_secs"],
                "requests": run.get("requests"),
                "responses": run.get("responses"),
                "throughput_rps": run.get("throughput_rps"),
                "latency": run.get("latency"),
                "valid": run["valid"],
                "qdisc": run["qdisc"],
                "loadavg_after": run["loadavg_after"],
            }
            for run in runs
        ],
    }


def write_json(path, data):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n")
    os.replace(temporary, path)


def compare(args):
    if sys.platform != "linux":
        raise SystemExit("spate_compare.py must run inside the isolated Linux VM")
    if not Path(TC).is_file():
        raise SystemExit(f"missing {TC}")
    if shutil.which("sudo") is None:
        raise SystemExit("missing sudo")
    for path in (args.benchmark, args.server):
        if not path.is_file():
            raise SystemExit(f"missing prebuilt executable: {path}")
    if args.output.exists() and not args.resume:
        raise SystemExit(f"output already exists (use --resume or new path): {args.output}")
    selected = SCENARIOS
    if args.scenarios:
        wanted = [name.strip() for name in args.scenarios.split(",") if name.strip()]
        by_name = {scenario["name"]: scenario for scenario in SCENARIOS}
        unknown = [name for name in wanted if name not in by_name]
        if unknown:
            raise SystemExit(f"unknown scenario(s): {', '.join(unknown)}")
        selected = [by_name[name] for name in wanted]
    expected_runs = (
        args.rounds * sum(len(s["clients"]) for s in selected) * len(TRANSPORTS)
    )
    meta = build_meta(args, selected)
    meta["expected_runs"] = expected_runs
    runs = []
    if args.resume and args.output.exists():
        existing = json.loads(args.output.read_text())
        old_meta = existing.get("meta", {})
        if old_meta.get("source_commit") != meta["source_commit"]:
            raise SystemExit("cannot resume: source_commit mismatch")
        if old_meta.get("binaries") != meta["binaries"]:
            raise SystemExit("cannot resume: binary hash mismatch")
        if old_meta.get("scenarios") != meta["scenarios"]:
            raise SystemExit("cannot resume: scenario list mismatch")
        if old_meta.get("conditions", {}).get("rounds") != args.rounds:
            raise SystemExit("cannot resume: rounds mismatch")
        runs = existing.get("runs", [])
    completed = {(run["scenario"], run["transport"], run["round"], run["clients"]) for run in runs}
    manifest_path = args.manifest or args.output.with_name(args.output.stem + ".manifest.json")
    temp_dir = Path(tempfile.mkdtemp(prefix="spate-compare-"))
    new_runs = 0
    counter = 0
    final_qdisc = cleanup_qdisc()
    interrupted = False
    previous_handlers = {}

    def handle_signal(signum, frame):
        nonlocal interrupted
        interrupted = True
        raise KeyboardInterrupt

    for sig in (signal.SIGINT, signal.SIGTERM):
        previous_handlers[sig] = signal.getsignal(sig)
        signal.signal(sig, handle_signal)
    try:
        for scenario in selected:
            for clients in scenario["clients"]:
                for round_index in range(1, args.rounds + 1):
                    for transport in TRANSPORTS:
                        key = (scenario["name"], transport, round_index, clients)
                        if key in completed:
                            continue
                        if args.max_runs is not None and new_runs >= args.max_runs:
                            break
                        counter += 1
                        print(
                            f"run {len(runs) + 1}/{expected_runs}: {scenario['name']} "
                            f"{transport} r{round_index} c{clients}",
                            flush=True,
                        )
                        record = run_benchmark(
                            args, scenario, transport, round_index, clients, temp_dir, counter
                        )
                        runs.append(record)
                        completed.add(key)
                        new_runs += 1
                        complete = len(runs) == expected_runs
                        meta["completed_runs"] = len(runs)
                        meta["complete"] = complete
                        meta["final_qdisc"] = final_qdisc
                        write_json(args.output, {"meta": meta, "runs": runs})
                        write_json(
                            manifest_path,
                            manifest_from(meta, runs, complete, final_qdisc),
                        )
                        print(
                            f"  exit={record['exit_code']} timed_out={record['timed_out']} "
                            f"elapsed={record['elapsed_secs']}s valid={record['valid']} "
                            f"req={record.get('requests')} resp={record.get('responses')} "
                            f"rps={record.get('throughput_rps')}",
                            flush=True,
                        )
                    if args.max_runs is not None and new_runs >= args.max_runs:
                        break
                if args.max_runs is not None and new_runs >= args.max_runs:
                    break
            if args.max_runs is not None and new_runs >= args.max_runs:
                break
    except KeyboardInterrupt:
        interrupted = True
        raise
    finally:
        final_qdisc = cleanup_qdisc()
        shutil.rmtree(temp_dir, ignore_errors=True)
        for sig, handler in previous_handlers.items():
            if handler is not None:
                signal.signal(sig, handler)
    complete = len(runs) == expected_runs
    meta["completed_runs"] = len(runs)
    meta["complete"] = complete
    meta["final_qdisc"] = final_qdisc
    meta["updated_unix"] = int(time.time())
    write_json(args.output, {"meta": meta, "runs": runs})
    write_json(manifest_path, manifest_from(meta, runs, complete, final_qdisc))
    failures = manifest_from(meta, runs, complete, final_qdisc)["failures"]
    print(
        f"completed {len(runs)}/{expected_runs}; complete={complete}; "
        f"failures={failures}; final_qdisc={final_qdisc!r}",
        flush=True,
    )
    if interrupted:
        return 130
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--benchmark", type=Path, required=True)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, default=None)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--duration", type=int, default=5)
    parser.add_argument("--timeout", type=int, default=60)
    parser.add_argument("--settle", type=float, default=0.2)
    parser.add_argument("--scenarios", default=None)
    parser.add_argument("--max-runs", type=int, default=None)
    parser.add_argument("--resume", action="store_true")
    args = parser.parse_args()
    if min(args.rounds, args.warmup, args.duration, args.timeout) <= 0:
        parser.error("rounds, warmup, duration and timeout must be positive")
    if args.max_runs is not None and args.max_runs <= 0:
        parser.error("max-runs must be positive")
    return compare(args)


if __name__ == "__main__":
    raise SystemExit(main())
