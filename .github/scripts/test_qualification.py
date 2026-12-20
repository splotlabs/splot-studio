#!/usr/bin/env python3
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""c18-report-fixture. These cases are synthetic, never release evidence."""

from contextlib import redirect_stderr
import io
import json
import unittest

import qualification as q

BUILD = {
    "commit": "a" * 40, "codec": "b" * 40, "target": "x86_64-unknown-linux-gnu",
    "package_target": "linux-x86_64", "version": "1.0.0", "package_id": "SplotLabs.SplotStudio",
    "rustc": "test compiler",
}


def capture(lines, code=0):
    return {"build": BUILD, "host": "Linux", "command": q.GATE, "exit": code, "tests": q.collect(lines)}


def workload():
    return {
        "studio_version": "1.0.0", "os": "linux", "arch": "x86_64", "codec": BUILD["codec"],
        "renderer": "software", "debug_assertions": True, "size": [1320, 840],
        "sha256": dict.fromkeys(("y4m8", "y4m10", "ivf8", "ivf10", "encode", "stream",
                                 "dense", "truncated"), "a" * 64),
        "padding_mib": 32, "cold_us": [1, 2], "warm_us": [3, 4], "cancel_us": 5,
        "seek_us": {"n": 20, "p50": 6, "p95": 7},
        "peaks": {"peak_visible_bytes": 8, "peak_rss_kib": None},
    }


def native_records():
    oracle = json.loads(q.ORACLE.read_bytes())
    records = [
        f"c18-coverage-gate {name} supported-tested {v['ivf_sha256']} {v['avm_raw_sha256']} {BUILD['codec']}"
        for name, v in oracle["fixtures"].items()
    ]
    return oracle, records


class Qualification(unittest.TestCase):
    def test_c18_complete_run_and_rejected_trace(self):
        oracle, native = native_records()
        trace = {
            "codec": BUILD["codec"], "engine": {"version": BUILD["version"]},
            "source_sha256": "1" * 64, "output_sha256": "2" * 64,
            "off_us": 10, "on_us": 13, "write_us": 2, "sidecar_bytes": 100,
        }

        def vector(label, status):
            return f"c18-coverage-gate {label} {status} {'1' * 64} {BUILD['codec']}"

        records = {
            q.NATIVE: native,
            q.LOAD: ["c18-load " + json.dumps(workload())],
            q.TRACE: ["c18-trace " + json.dumps(dict(trace, depth=d)) for d in (8, 10)],
            q.INSPECT: [vector(v, "supported-tested") for v in ("IVF", "Annex B", "truncated")],
            q.REFUSAL: [vector(v, "unsupported") for v in ("PQ", "crop")],
            q.PQ: [vector("raw PQ", "supported-unverified")],
            q.VISUAL: [],
        }
        lines = [f"test {name} ... ok" for name in records]
        for name, rows in records.items():
            lines.extend([f"---- {name} stdout ----", *rows])
        run = capture(lines)
        for inline in (False, True):
            report, failed = q.render(run, BUILD, oracle, inline=inline)
            self.assertFalse(failed)
            for label, _ in q.CASES.values():
                self.assertIn(f"| {label} | Passed |", report)
            self.assertIn("Pixel golden | Passed", report)
            self.assertIn("Physical display | Unverified", report)
            self.assertIn("Y4M for these inputs | Unsupported", report)

        rows = run["tests"][q.TRACE]["records"]
        rows[1] = rows[1].replace(BUILD["codec"], "c" * 40)
        with redirect_stderr(io.StringIO()) as errors:
            report, failed = q.render(run, BUILD, oracle, inline=True)
        self.assertIn("Different measurement codec", errors.getvalue())
        self.assertTrue(failed)
        self.assertIn("Trace capture and output equivalence | Failed", report)
        self.assertIn("vs AVM | Passed", report)
        self.assertIn("c" * 40, report)
        self.assertNotIn("one job per mode", report)

    def test_c18_report_fixture(self):
        record = workload()
        run = capture([
            f"test {q.LOAD} ... ok", f"test {q.VISUAL} ... FAILED", f"test {q.NATIVE} ... FAILED",
            f"---- {q.LOAD} stdout ----", f"c18-load {json.dumps(record)}",
            f"---- {q.NATIVE} stdout ----", "Error: supported-unverified: missing AVM evidence",
            f"---- {q.VISUAL} stdout ----", "unexpected private path",
        ], 101)
        summary, failed = q.render(run, BUILD, None)
        self.assertTrue(failed)
        self.assertIn("concurrent Compare | Passed", summary)
        self.assertIn("Pixel golden | Failed", summary)
        self.assertIn("vs AVM | Unverified", summary)
        self.assertIn("Physical display | Unverified", summary)
        self.assertIn("p95 7 µs", summary)
        self.assertIn("children) unverified", summary)
        self.assertIn("](evidence.json)", summary)
        self.assertNotIn(b"private path", q.encode(run))
        inline, failed = q.render(run, BUILD, None, inline=True)
        self.assertTrue(failed)
        self.assertIn("Pixel golden | Failed", inline)
        self.assertNotIn("evidence.json", inline)
        self.assertIn("~~~json\n" + q.encode(run).decode() + "~~~", inline)
        self.assertNotIn("private path", inline)
        with self.assertRaisesRegex(ValueError, "Different load build"):
            q.measurements(q.LOAD, f"c18-load {json.dumps(record)}", dict(BUILD, version="1.0.1"))

    def test_missing_and_failed_checks_do_not_pass(self):
        for lines, code in [([], 0), ([f"test {q.LOAD} ... ok"], 0),
                            ([f"test {q.LOAD} ... FAILED"], 101)]:
            summary, failed = q.render(capture(lines, code), BUILD, None)
            self.assertTrue(failed)
            self.assertNotIn("concurrent Compare | Passed", summary)
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            q.collect([f"test {q.LOAD} ... ok"] * 2)

    def test_mismatched_hashes_and_codec(self):
        oracle, records = native_records()
        q.coverage(q.NATIVE, records, BUILD["codec"], oracle)
        with self.assertRaisesRegex(ValueError, "codec"):
            q.coverage(q.NATIVE, records, "c" * 40, oracle)
        records[0] = records[0].replace(records[0].split()[-2], "0" * 64)
        with self.assertRaisesRegex(ValueError, "hash pairs"):
            q.coverage(q.NATIVE, records, BUILD["codec"], oracle)

    def test_stale_report_and_different_package(self):
        package = dict(BUILD, dirty=False, profile="release")
        q.check_build(BUILD, package)
        for key in ("commit", "version", "package_target", "target", "rustc"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                q.check_build(BUILD, dict(package, **{key: "different"}))
        for key in ("commit", "codec", "target", "rustc"):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "Stale"):
                q.render(capture([]), dict(BUILD, **{key: "different"}), None)


if __name__ == "__main__":
    unittest.main()
