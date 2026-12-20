#!/usr/bin/env python3
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Capture the native full gate once. Keep only named C18 evidence."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys

from stable_release import REPOSITORY, ROOT, command, file_digest, head, require, summarize

GATE = ["cargo", "xtask", "ci"]
FIXTURES = "crates/studio-engine/tests/preview/fixtures"
ORACLE = Path(FIXTURES) / "c18-oracle.json"
EXPORT = "export::coverage::c18_coverage_gate_"
NATIVE = EXPORT + "native_samples"
PQ = EXPORT + "raw_pq_retains_native_samples_and_per_output_color"
REFUSAL = EXPORT + "y4m_refuses_pq_and_changing_geometry_without_publishing"
INSPECT = "cli::c18_coverage_gate_inspection"
LOAD = "c05_paired_clock_continuous_compare_transport_and_load_qualification"
TRACE = "inspect::trace::tests::a_trace_does_not_change_the_output_at_both_depths"
VISUAL = "visual_regression_determinism_baselines_and_golden_check"
CASES = {
    NATIVE: ("Native 8/10-bit samples vs AVM", 5),
    INSPECT: ("IVF and Annex B inspection", 3),
    REFUSAL: ("Y4M refusal for PQ and changing geometry", 2),
    PQ: ("Raw PQ regression", 1),
    LOAD: ("Indexing and concurrent Compare", 1),
    TRACE: ("Trace capture and output equivalence", 2),
    VISUAL: ("Visual determinism and baseline integrity", 0),
}


def identity():
    contract = json.loads(command("cargo", "xtask", "release-contract"))
    inputs = Path("crates/studio-app/release-inputs.json")
    return {
        **contract, "commit": head(), "rustc": command("rustc", "--version"),
        "codec": json.loads(inputs.read_bytes())["splot_revision"],
        "lock_sha256": file_digest(Path("Cargo.lock"))[1],
        "inputs_sha256": file_digest(inputs)[1],
        "profile": "dev/test",
    }


def collect(lines):
    # libtest --show-output groups each test's captured output after its result.
    # Never copy arbitrary logs, panic text, paths or media to the artifact.
    tests = {name: {"result": "unverified", "records": []} for name in CASES}
    current = None
    for line in lines:
        line = line.rstrip()
        result = re.fullmatch(r"test (\S+) \.\.\. (ok|FAILED)", line)
        section = re.fullmatch(r"---- (\S+) stdout ----", line)
        if result and result[1] in tests:
            test = tests[result[1]]
            require(test["result"] == "unverified", "Duplicate qualification result.")
            test["result"] = result[2]
        if section:
            current = tests.get(section[1])
        elif not line:
            current = None
        elif current and line.startswith(("c18-coverage-gate ", "c18-load ", "c18-trace ")):
            current["records"].append(line)
        elif current and "supported-unverified:" in line:
            current["missing"] = True
    return tests


def measurements(name, line, build, depth=None):
    prefix, data = line.split(" ", 1)
    require(prefix == ("c18-load" if name == LOAD else "c18-trace"), "Wrong measurement.")
    record = json.loads(data)
    require(record["codec"] == build["codec"], "Different measurement codec.")
    if name == TRACE:
        require(all(re.fullmatch("[0-9a-f]{64}", record[key]) for key in ("source_sha256", "output_sha256")),
                "Missing trace fixture identity.")
        require(record["depth"] == depth and record["engine"]["version"] == build["version"],
                "Different trace depth or engine version.")
        return [
            f"Three 64 × 64 {depth}-bit Y4M frames, one job per mode, off first. "
            f"Off {record['off_us']} µs, on {record['on_us']} µs. "
            f"Writing the sidecar took {record['write_us']} µs ({record['sidecar_bytes']} bytes). "
            f"The two {'IVF' if depth == 8 else 'Annex B'} files matched byte for byte."
        ]
    target = build["target"].split("-")
    require(record["arch"] == target[0] and record["os"] == build["package_target"].split("-")[0]
            and record["studio_version"] == build["version"] and record["debug_assertions"]
            and record["renderer"] == "software", "Different load build or renderer.")
    require(all(re.fullmatch("[0-9a-f]{64}", record["sha256"][key])
                for key in ("y4m8", "y4m10", "ivf8", "ivf10", "encode", "stream", "dense", "truncated")),
            "Missing workload fixture identity.")
    seek = record["seek_us"]
    peaks = record["peaks"]
    rss = (peaks.get("peak_rss_kib") or {}).get("combined")
    return [
        f"{record['padding_mib']} MiB of padding. Headless Slint software, "
        f"{record['size'][0]} × {record['size'][1]}. First draw and full index in µs "
        f"(cold {record['cold_us']}, warm {record['warm_us']}). "
        f"Cancellation took {record['cancel_us']} µs.",
        f"{seek['n']} seeks during encode, median {seek['p50']} µs and p95 {seek['p95']} µs. "
        f"Sampled peak RSS (app and children) {str(rss) + ' KiB' if rss is not None else 'unverified'}. "
        f"Peak visible files {peaks['peak_visible_bytes']} bytes.",
    ]


def coverage(name, records, codec, oracle):
    rows = []
    pairs = set()
    for line in records:
        vector, status, hashes = re.split(r" (supported-tested|supported-unverified|unsupported) ", line)
        wanted = {PQ: "supported-unverified", REFUSAL: "unsupported"}.get(name, "supported-tested")
        require(status == wanted, "Different capability status.")
        require(vector.startswith("c18-coverage-gate "), "Wrong coverage record.")
        fields = hashes.replace('"', '').split()
        require(fields and fields.pop() == codec, "Different coverage codec.")
        require(fields and re.fullmatch("[0-9a-f]{64}", fields[0]), "Missing input digest.")
        if name == NATIVE:
            pairs.add(tuple(fields))
        rows.append(vector.split(" ", 1)[1])
    require(len(set(rows)) == len(rows), "Repeated coverage vector.")
    if name == NATIVE:
        expected = {(v["ivf_sha256"], v["avm_raw_sha256"]) for v in oracle["fixtures"].values()}
        require(len(expected) == len(records) and pairs == expected, "Different AVM hash pairs.")
    return ", ".join(rows)


def render(evidence, build, oracle, *, inline=False):
    def link(label):
        return label if inline else f"[{label}](evidence.json)"

    require(evidence["build"] == build and evidence["command"] == GATE, "Stale build or command.")
    tests = evidence["tests"]
    require(set(tests) == set(CASES), "Incomplete test inventory.")
    source = f"https://github.com/{REPOSITORY}/blob/{build['commit']}"
    host = evidence["host"]
    digest = hashlib.sha256(encode(evidence)).hexdigest()
    lines = [
        f"# Studio {build['version']} · {build['package_target']}", "",
        f"Studio {build['commit']} · Splot {build['codec']}", "",
        f"{host} · {build['target']} · {build['rustc']} · dev/test", "",
        "This run covers the test build only. Installer and physical display checks are separate.", "",
        f"{link('Native results and fixture hashes')} · SHA-256 {digest}", "",
        "| Check | Result | Evidence |", "| --- | --- | --- |",
    ]
    failed = evidence["exit"] != 0
    lines.append(f"| {' '.join(GATE)} | {'Failed' if failed else 'Passed'} | Exit {evidence['exit']} |")
    notes = []
    for name, (label, count) in CASES.items():
        test = tests[name]
        records = test["records"]
        result = test["result"]
        detail = link("Test result")
        if count:
            detail += f" · {len(records)}/{count} records"
        if name == NATIVE and (not oracle or test.get("missing")):
            failed = True
            state = "Unverified"
            detail += " · Missing AVM oracle"
        elif result != "ok" or len(records) != count:
            failed = True
            state = "Failed" if result == "FAILED" else "Unverified"
            if test.get("missing"):
                detail += " · Missing evidence"
        else:
            # A rejected record must still reach the operator with the other results.
            try:
                if name == TRACE:
                    pair = [measurements(name, line, build, depth)
                            for depth, line in zip((8, 10), records)]
                    for note in pair:
                        notes.extend(note)
                elif name == LOAD:
                    notes.extend(measurements(name, records[0], build))
                elif count:
                    detail = link(coverage(name, records, build["codec"], oracle))
            except (ValueError, KeyError, TypeError, AttributeError, IndexError) as error:
                failed = True
                state = "Failed"
                detail = link("Rejected evidence")
                print(f"{label}. {error}", file=sys.stderr)
            else:
                state = "Passed"
        lines.append(f"| {label} | {state} | {detail} |")
        if name == REFUSAL and state == "Passed":
            lines.append("| Y4M for these inputs | Unsupported | Refused without publication |")
        if name == VISUAL:
            golden = state if build["package_target"] == "linux-x86_64" else "Unverified"
            lines.append(f"| Pixel golden | {golden} | [Linux x64 baseline]({source}/crates/"
                         "studio-app/tests/visual_baselines/linux-x86_64/manifest.json) |")
    lines.extend([
        "| Raw PQ independent oracle | Unverified | Local regression hash only |",
        f"| Physical display | Unverified | [Headless tests only]({source}/{FIXTURES}/README.md#c18-load) |", "",
        "## Measurements", "", *[note + "\n" for note in notes],
        "Cold clears the Studio cache only. Samples at 200 ms intervals can miss peaks. "
        "Null values are unverified. Repeat on the same host before setting thresholds. "
        "One trace pair does not establish a slowdown.", "",
        f"[Fixture licences, generators and measurement policy]({source}/{FIXTURES}/README.md#c18-coverage-gate)",
    ])
    if evidence.get("run"):
        lines.append(f"[CI log and failure artifacts]({evidence['run']})")
    if oracle:
        lines.append(f"[AVM {oracle['avm_revision']} hash pairs]({source}/{ORACLE.as_posix()}) "
                     f"from Splot {oracle['splot_revision']} · {oracle['license']}")
    else:
        lines.append("AVM hash pairs unavailable. Independent verification is missing.")
    if inline:
        lines.extend(["", "<details><summary>Native evidence</summary>", "",
                      "~~~json", encode(evidence).decode().rstrip(), "~~~", "", "</details>"])
    return "\n".join(lines) + "\n", failed


def encode(value):
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()


def run_gate():
    env = dict(os.environ, SPLOT_STUDIO_QUALIFICATION="1")
    env.pop("RUST_TEST_NOCAPTURE", None)
    with subprocess.Popen(GATE, stdout=subprocess.PIPE, env=env) as proc:
        def output():
            for raw in proc.stdout:
                sys.stdout.buffer.write(raw)
                sys.stdout.buffer.flush()
                yield raw.decode(errors="replace")

        tests = collect(output())
    return {
        "command": GATE, "exit": proc.returncode, "tests": tests,
        "host": f"{platform.system()} {platform.mac_ver()[0] or platform.release()} {platform.machine()}",
        "settings": {key: os.getenv(key) for key in ("CARGO_PROFILE_DEV_DEBUG", "CARGO_INCREMENTAL",
                                                     "RUST_TEST_THREADS", "SPLOT_C18_LOAD")},
    }


def check_build(build, package):
    require(package["dirty"] is False and package["profile"] == "release", "Use a clean release build.")
    for key in ("commit", "target", "package_target", "version", "package_id", "rustc"):
        require(package[key] == build[key], f"Different BUILD.json {key}.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    destination = parser.add_mutually_exclusive_group(required=True)
    destination.add_argument("directory", type=Path, nargs="?")
    destination.add_argument("--job-summary", action="store_true", help="Write only the Actions summary.")
    parser.add_argument("--check", action="store_true", help="Check an existing report.")
    parser.add_argument("--build", type=Path, help="Compare package BUILD.json with this run.")
    parser.add_argument("--commit", help="Require the checked-out CI or release commit.")
    args = parser.parse_args()
    if args.job_summary:
        require(not args.check, "Supply a local directory for --check.")
        require(os.getenv("GITHUB_STEP_SUMMARY"), "Run --job-summary in GitHub Actions.")
    require(Path.cwd().resolve() == ROOT, "Run this command from the Studio root.")
    require(not command("git", "status", "--porcelain"), "Use a clean Studio checkout.")
    build = identity()
    require(not args.commit or args.commit == build["commit"], "Wrong source commit.")
    oracle = json.loads(ORACLE.read_bytes()) if ORACLE.exists() else None
    if args.directory:
        data = args.directory / "evidence.json"
        summary = args.directory / "qualification.md"
    if args.check:
        original = data.read_bytes()
        evidence = json.loads(original)
        require(original == encode(evidence), "The evidence file changed.")
    else:
        require(not os.getenv("CARGO_BUILD_TARGET") and not os.getenv("SPLOT_STUDIO_VISUAL_BASELINE_DIR"),
                "Use the native target and the default visual baseline.")
        if args.directory:
            args.directory.mkdir(parents=True)
        evidence = run_gate()
        evidence["build"] = build
        if os.getenv("GITHUB_RUN_ID"):
            evidence["run"] = (f"https://github.com/{REPOSITORY}/actions/runs/"
                               f"{int(os.environ['GITHUB_RUN_ID'])}/attempts/{int(os.environ['GITHUB_RUN_ATTEMPT'])}")
        require(head() == build["commit"] and not command("git", "status", "--porcelain"),
                "The checkout changed during qualification.")
    markdown, failed = render(evidence, build, oracle, inline=args.job_summary)
    if args.job_summary:
        summarize(markdown)
    elif args.check:
        require(summary.read_bytes() == markdown.encode(), "Stale summary or changed evidence.")
    else:
        with data.open("xb") as file:
            file.write(encode(evidence))
        with summary.open("xb") as file:
            file.write(markdown.encode())
    if args.build:
        check_build(build, json.loads(args.build.read_bytes()))
    require(not failed, "Qualification failed or evidence is incomplete. See the report.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"Qualification error. {error}")
