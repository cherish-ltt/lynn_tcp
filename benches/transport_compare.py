#!/usr/bin/env python3
"""Paired TCP / KCP(fast) / Spate (plaintext + TLS 1.3) study over tc netem on loopback.

Run inside the isolated Linux benchmark VM. Every cell starts a fresh independent
bench_echo_server process, configures the lo root netem qdisc, executes one model-1
cell under a hard timeout, and removes the qdisc in finally. All runs (including
failures/timeouts) are retained in the structured JSON output.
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

TC = "/usr/sbin/tc"
SUDO_TC = ["sudo", TC]
SEED = "42"

MODES = [
    ("tcp", "tcp", False),
    ("kcp", "kcp", False),
    ("spate", "spate", False),
    ("tcp-tls", "tcp", True),
    ("kcp-tls", "kcp", True),
    ("spate-tls", "spate", True),
]

SCENARIOS = [
    {
        "name": "clean",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": [],
        "description": "no netem, 0% loss, 0ms delay, 128 B",
    },
    {
        "name": "delay10",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "10ms"],
        "description": "delay 10ms per direction on lo (RTT ~20ms), 128 B",
    },
    {
        "name": "delay50",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "50ms"],
        "description": "delay 50ms per direction on lo (RTT ~100ms), 128 B",
    },
    {
        "name": "delay100",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "100ms"],
        "description": "delay 100ms per direction on lo (RTT ~200ms), 128 B",
    },
    {
        "name": "delay200",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "200ms"],
        "description": "delay 200ms per direction on lo (RTT ~400ms), 128 B",
    },
    {
        "name": "loss1_delay10",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "10ms", "loss", "1%", "seed", SEED],
        "description": "delay 10ms + loss 1% seed 42, 128 B",
    },
    {
        "name": "loss1_delay50",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "50ms", "loss", "1%", "seed", SEED],
        "description": "delay 50ms + loss 1% seed 42, 128 B",
    },
    {
        "name": "loss1_delay100",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "100ms", "loss", "1%", "seed", SEED],
        "description": "delay 100ms + loss 1% seed 42, 128 B",
    },
    {
        "name": "loss1_delay200",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "200ms", "loss", "1%", "seed", SEED],
        "description": "delay 200ms + loss 1% seed 42, 128 B",
    },
    {
        "name": "loss10_delay10",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "10ms", "loss", "10%", "seed", SEED],
        "description": "delay 10ms + loss 10% seed 42, 128 B",
    },
    {
        "name": "loss10_delay50",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "50ms", "loss", "10%", "seed", SEED],
        "description": "delay 50ms + loss 10% seed 42, 128 B",
    },
    {
        "name": "loss10_delay100",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "100ms", "loss", "10%", "seed", SEED],
        "description": "delay 100ms + loss 10% seed 42, 128 B",
    },
    {
        "name": "loss10_delay200",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "200ms", "loss", "10%", "seed", SEED],
        "description": "delay 200ms + loss 10% seed 42, 128 B",
    },
    {
        "name": "loss20_delay10",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "10ms", "loss", "20%", "seed", SEED],
        "description": "delay 10ms + loss 20% seed 42, 128 B",
    },
    {
        "name": "loss20_delay50",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "50ms", "loss", "20%", "seed", SEED],
        "description": "delay 50ms + loss 20% seed 42, 128 B",
    },
    {
        "name": "loss20_delay100",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "100ms", "loss", "20%", "seed", SEED],
        "description": "delay 100ms + loss 20% seed 42, 128 B",
    },
    {
        "name": "loss20_delay200",
        "payload_bytes": 128,
        "clients": [1, 32],
        "netem_args": ["delay", "200ms", "loss", "20%", "seed", SEED],
        "description": "delay 200ms + loss 20% seed 42, 128 B",
    },
    {
        "name": "delay50_loss0_4k",
        "payload_bytes": 4096,
        "clients": [1, 16],
        "netem_args": ["delay", "50ms"],
        "description": "delay 50ms + 0% loss, 4096 B",
    },
    {
        "name": "delay50_loss5_4k",
        "payload_bytes": 4096,
        "clients": [1, 16],
        "netem_args": ["delay", "50ms", "loss", "5%", "seed", SEED],
        "description": "delay 50ms + loss 5% seed 42, 4096 B",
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
        "memory_total_kb": mem_total_kb,
        "iproute2": subprocess.check_output([TC, "-V"], text=True).strip(),
        "tcp_congestion_control": read_text("/proc/sys/net/ipv4/tcp_congestion_control"),
        "tcp_sack": read_text("/proc/sys/net/ipv4/tcp_sack"),
        "network": "loopback lo only; root netem qdisc; no bandwidth cap",
    }


def tc_run(args):
    return subprocess.run([*SUDO_TC, *args], capture_output=True, text=True, check=False)


def reset_qdisc():
    return tc_run(["qdisc", "del", "dev", "lo", "root"])


def qdisc_show(stats=False):
    args = ["-s", "qdisc", "show", "dev", "lo"] if stats else ["qdisc", "show", "dev", "lo"]
    return tc_run(args).stdout.strip()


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
    return [
        *SUDO_TC, "qdisc", "add", "dev", "lo", "root", "netem", "limit", "10000",
        *scenario["netem_args"],
    ]


def apply_qdisc(scenario):
    reset_qdisc()
    command = netem_command(scenario)
    if command:
        completed = subprocess.run(command, capture_output=True, text=True, check=False)
        if completed.returncode != 0:
            raise RuntimeError(
                f"netem setup failed ({completed.returncode}): {completed.stderr.strip()}"
            )
    return command


def generate_tls_cert(temp_dir):
    ca_key = temp_dir / "ca.key"
    ca_cert = temp_dir / "ca.pem"
    srv_key = temp_dir / "server.key"
    srv_csr = temp_dir / "server.csr"
    srv_cert = temp_dir / "server.pem"
    ext_file = temp_dir / "server.ext"
    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "ec",
            "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-pkeyopt", "ec_param_enc:named_curve",
            "-keyout", str(ca_key), "-out", str(ca_cert),
            "-days", "1", "-nodes", "-subj", "/CN=lynn-bench-ca",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        ],
        check=True, capture_output=True, text=True,
    )
    subprocess.run(
        [
            "openssl", "req", "-newkey", "ec",
            "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-pkeyopt", "ec_param_enc:named_curve",
            "-keyout", str(srv_key), "-out", str(srv_csr),
            "-nodes", "-subj", "/CN=localhost",
        ],
        check=True, capture_output=True, text=True,
    )
    ext_file.write_text(
        "basicConstraints=critical,CA:FALSE\n"
        "keyUsage=critical,digitalSignature\n"
        "extendedKeyUsage=serverAuth\n"
        "subjectAltName=DNS:localhost,IP:127.0.0.1\n"
    )
    subprocess.run(
        [
            "openssl", "x509", "-req", "-in", str(srv_csr),
            "-CA", str(ca_cert), "-CAkey", str(ca_key), "-CAcreateserial",
            "-out", str(srv_cert), "-days", "1", "-extfile", str(ext_file),
        ],
        check=True, capture_output=True, text=True,
    )
    return ca_cert, srv_cert, srv_key


def validate_output(output, transport, use_tls, clients, payload, exit_code, timed_out):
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
        and result.get("tls") is use_tls
        and result.get("model") == 1
        and result.get("clients") == clients
        and result.get("success") is True
        and result.get("requests", 0) > 0
        and result.get("requests") == result.get("responses")
        and result.get("server_stop_succeeded") is True
        and len(outcomes) == clients
        and all(
            c.get("exit") == "window_complete"
            and c.get("requests", 0) > 0
            and c.get("requests") == c.get("responses")
            for c in outcomes
        )
    )


def crate_package_version(cargo_toml):
    in_package = False
    for line in cargo_toml.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[package]"
            continue
        if in_package and stripped.startswith("version"):
            return stripped.partition("=")[2].strip().strip('"')
    return "unknown"


def locked_dep_version(cargo_lock, crate_name):
    target_line = f'name = "{crate_name}"'
    lines = cargo_lock.splitlines()
    for idx, line in enumerate(lines):
        if line.strip() == target_line:
            for follow in lines[idx + 1 : idx + 5]:
                stripped = follow.strip()
                if stripped.startswith("version"):
                    return stripped.partition("=")[2].strip().strip('"')
                if stripped.startswith("[["):
                    break
    return "unknown"


def run_cell(args, scenario, mode_name, transport, use_tls, clients, round_index, ca_cert, cert, key, temp_dir):
    result_file = temp_dir / f"{scenario['name']}-{mode_name}-c{clients}-r{round_index}.json"
    if result_file.exists():
        result_file.unlink()
    env = {k: v for k, v in os.environ.items() if not k.startswith("LYNN_BENCH_")}
    env["LYNN_BENCH_TRANSPORT"] = transport
    env["LYNN_BENCH_SERVER"] = str(args.server.resolve())
    if transport == "kcp":
        env["LYNN_BENCH_KCP_MODE"] = "fast"
    if use_tls:
        env["LYNN_BENCH_TLS_CERT"] = str(cert.resolve())
        env["LYNN_BENCH_TLS_KEY"] = str(key.resolve())
        env["LYNN_BENCH_TLS_CA"] = str(ca_cert.resolve())
        env["LYNN_BENCH_TLS_NAME"] = "localhost"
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
    stdout = ""
    stderr = ""
    code = 127
    qdisc_stats = ""
    try:
        process = subprocess.Popen(
            command, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, start_new_session=True,
        )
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
        cleanup_qdisc()
    record = {
        "name": f"{scenario['name']}-{mode_name}-c{clients}-r{round_index}",
        "scenario": scenario["name"],
        "mode": mode_name,
        "transport": transport,
        "tls": use_tls,
        "round": round_index,
        "clients": clients,
        "payload_bytes": scenario["payload_bytes"],
        "netem_args": scenario["netem_args"],
        "elapsed_secs": round(ended - started, 3),
        "exit_code": code,
        "timed_out": timed_out,
        "qdisc": qdisc_stats,
        "valid": False,
    }
    if result_file.exists():
        try:
            output = json.loads(result_file.read_text())
            record["valid"] = validate_output(
                output, transport, use_tls, clients, scenario["payload_bytes"], code, timed_out
            )
            results = output.get("results") or []
            if results:
                r = results[0]
                record["requests"] = r.get("requests")
                record["responses"] = r.get("responses")
                record["throughput_rps"] = r.get("throughput_rps")
                record["latency"] = r.get("latency")
                record["connection_setup_ms"] = r.get("connection_setup_ms")
                exits = {}
                for c in r.get("client_outcomes") or []:
                    ex = c.get("exit", "unknown")
                    exits[ex] = exits.get(ex, 0) + 1
                record["client_exits"] = exits
        except (OSError, ValueError) as error:
            record["result_error"] = str(error)
    else:
        record["result_error"] = "benchmark JSON output missing"
        if stderr:
            record["stderr_tail"] = stderr.strip().splitlines()[-3:]
    if args.settle > 0:
        time.sleep(args.settle)
    return record


def write_json(path, data):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n")
    os.replace(tmp, path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--benchmark", type=Path, required=True)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--duration", type=int, default=5)
    parser.add_argument("--timeout", type=int, default=60)
    parser.add_argument("--settle", type=float, default=0.1)
    parser.add_argument("--modes", default=None)
    parser.add_argument("--scenarios", default=None)
    parser.add_argument("--resume", action="store_true")
    args = parser.parse_args()

    if sys.platform != "linux":
        raise SystemExit("transport_compare.py must run inside the isolated Linux VM")
    if not Path(TC).is_file() or shutil.which("sudo") is None:
        raise SystemExit("missing tc or sudo")

    selected_modes = MODES
    if args.modes:
        wanted = {m.strip() for m in args.modes.split(",") if m.strip()}
        selected_modes = [m for m in MODES if m[0] in wanted]
    selected_scenarios = SCENARIOS
    if args.scenarios:
        wanted = [s.strip() for s in args.scenarios.split(",") if s.strip()]
        by_name = {s["name"]: s for s in SCENARIOS}
        selected_scenarios = [by_name[n] for n in wanted]

    root = Path(__file__).resolve().parents[1]
    cargo_toml = (root / "Cargo.toml").read_text()
    cargo_lock = (root / "Cargo.lock").read_text()
    expected_runs = (
        args.rounds
        * sum(len(s["clients"]) for s in selected_scenarios)
        * len(selected_modes)
    )
    meta = {
        "study": "TCP/KCP(fast)/Spate (plain & TLS 1.3) tc netem comparison",
        "study_date": time.strftime("%Y-%m-%d", time.gmtime()),
        "source_commit": args.revision,
        "crate_version": crate_package_version(cargo_toml),
        "kcp_ovo_version": locked_dep_version(cargo_lock, "kcp-ovo"),
        "spate_udp_version": locked_dep_version(cargo_lock, "spate-udp"),
        "rustc": subprocess.check_output(["rustc", "-Vv"], text=True),
        "environment": environment_meta(),
        "binaries": {
            "benchmark": {"path": str(args.benchmark.resolve()), "sha256": sha256(args.benchmark)},
            "server": {"path": str(args.server.resolve()), "sha256": sha256(args.server)},
        },
        "cargo_lock_sha256": sha256(root / "Cargo.lock"),
        "source_sha256": source_digest(root),
        "conditions": {
            "model": 1,
            "modes": [m[0] for m in selected_modes],
            "kcp": "fast (KcpConfig::default(): nodelay=true, interval=10ms, fastresend=2, nocwnd=true)",
            "spate": f"SpateConfig::default() (spate-udp {locked_dep_version(cargo_lock, 'spate-udp')})",
            "tls": "TLS 1.3, self-signed P-256 named-curve ECDSA cert (localhost/127.0.0.1)",
            "rounds": args.rounds,
            "warmup_secs": args.warmup,
            "duration_secs": args.duration,
            "run_timeout_secs": args.timeout,
            "server": "fresh independent bench_echo_server per run, 4 Tokio workers, no logs",
        },
        "scenarios": selected_scenarios,
        "expected_runs": expected_runs,
    }

    runs = []
    if args.resume and args.output.exists():
        existing = json.loads(args.output.read_text())
        runs = existing.get("runs", [])
    completed = {(r["scenario"], r["mode"], r["clients"], r["round"]) for r in runs}

    temp_dir = Path(tempfile.mkdtemp(prefix="transport-compare-"))
    ca_cert, cert, key = generate_tls_cert(temp_dir)
    cleanup_qdisc()
    try:
        for scenario in selected_scenarios:
            for clients in scenario["clients"]:
                for round_index in range(1, args.rounds + 1):
                    for mode_name, transport, use_tls in selected_modes:
                        k = (scenario["name"], mode_name, clients, round_index)
                        if k in completed:
                            continue
                        print(
                            f"[{len(runs) + 1}/{expected_runs}] {scenario['name']} "
                            f"{mode_name} c{clients} r{round_index}",
                            flush=True,
                        )
                        rec = run_cell(
                            args, scenario, mode_name, transport, use_tls,
                            clients, round_index, ca_cert, cert, key, temp_dir,
                        )
                        runs.append(rec)
                        completed.add(k)
                        meta["completed_runs"] = len(runs)
                        meta["complete"] = len(runs) == expected_runs
                        write_json(args.output, {"meta": meta, "runs": runs})
                        lat = rec.get("latency") or {}
                        print(
                            f"  exit={rec['exit_code']} valid={rec['valid']} "
                            f"req={rec.get('requests')} resp={rec.get('responses')} "
                            f"rps={rec.get('throughput_rps')} p99={lat.get('p99_ms')}ms "
                            f"elapsed={rec['elapsed_secs']}s",
                            flush=True,
                        )
    finally:
        meta["final_qdisc"] = cleanup_qdisc()
        meta["completed_runs"] = len(runs)
        meta["complete"] = len(runs) == expected_runs
        write_json(args.output, {"meta": meta, "runs": runs})
        shutil.rmtree(temp_dir, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
