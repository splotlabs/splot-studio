# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

from contextlib import redirect_stderr, redirect_stdout
import hashlib
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
from io import StringIO
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
import unittest
from unittest.mock import patch

from verify_stable_downloads import check_download, check_latest_response, local_installers, verify

INSTALLER = b"final installer bytes"
EXPECTED = (len(INSTALLER), hashlib.sha256(INSTALLER).hexdigest())
LATEST = "/releases/latest/download/installer"
RELEASE = "/releases/download/v1.2.3/installer"
CDN = "/cdn/installer"


class Server(BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.requests.append(self.path)
        status, location, body = self.server.responses[self.path]
        self.send_response(status)
        if location:
            self.send_header("Location", location)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if body:
            self.wfile.write(body)

    def log_message(self, *_):
        pass


class LocalInstallers(unittest.TestCase):
    def test_reads_each_alias_from_the_release_contract(self):
        tag = "v1.2.3"

        aliases = {f"{target}.installer": EXPECTED for target in ("first", "second", "additional")}
        contracts = [{"tag": tag, "download_alias": alias} for alias in aliases]

        def contract(command, **_kwargs):
            self.assertEqual(
                command, ["cargo", "xtask", "release-contract", "--all-targets", "--tag", tag],
            )
            return json.dumps(contracts)

        with TemporaryDirectory() as temporary:
            directory = Path(temporary)
            for alias in aliases:
                (directory / alias).write_bytes(INSTALLER)
            with patch("verify_stable_downloads.subprocess.check_output", side_effect=contract):
                self.assertEqual(local_installers(tag, directory), aliases)

    def test_rejects_contract_for_wrong_tag(self):
        contract = json.dumps([{"tag": "v1.2.2"}])
        with patch("verify_stable_downloads.subprocess.check_output", return_value=contract):
            with self.assertRaisesRegex(ValueError, "returned the wrong tag"):
                local_installers("v1.2.3", Path("."))


class AliasResponse(unittest.TestCase):
    def test_selects_final_response_after_connect_and_early_hints(self):
        origin = "https://example.test"
        headers = (
            b"HTTP/1.1 200 Connection established\r\n\r\n"
            b"HTTP/2 103\r\nLink: </installer>; rel=preload\r\n\r\n"
            b"HTTP/2 302\r\nLocation: " + RELEASE.encode("ascii") + b"\r\n\r\n"
        )
        check_latest_response(headers, origin + LATEST, origin + RELEASE)

        with self.assertRaisesRegex(ValueError, "did not redirect to"):
            check_latest_response(
                headers.replace(b"v1.2.3", b"v1.2.2"), origin + LATEST, origin + RELEASE,
            )


class PublicDownloads(unittest.TestCase):
    def setUp(self):
        self.server = HTTPServer(("127.0.0.1", 0), Server)
        self.server.requests = []
        self.server.responses = {
            LATEST: (302, RELEASE, b""),
            RELEASE: (302, CDN, b""),
            CDN: (200, None, INSTALLER),
        }
        self.origin = f"http://127.0.0.1:{self.server.server_port}"
        self.worker = Thread(target=self.server.serve_forever)
        self.worker.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.worker.join)
        self.addCleanup(self.server.shutdown)

    def check(self):
        with patch.dict(os.environ, {"no_proxy": "127.0.0.1", "NO_PROXY": "127.0.0.1"}):
            check_download(self.origin + LATEST, self.origin + RELEASE, EXPECTED, protocol="=http")

    def test_correct_release_and_bytes(self):
        self.check()

    def test_old_release_with_identical_bytes(self):
        old = "/releases/download/v1.2.2/installer"
        self.server.responses[LATEST] = (302, old, b"")
        self.server.responses[old] = (302, CDN, b"")
        with self.assertRaisesRegex(ValueError, "did not redirect to"):
            self.check()
        self.assertEqual(self.server.requests, [LATEST])

    def test_direct_response_with_identical_bytes(self):
        self.server.responses[LATEST] = (200, None, INSTALLER)
        with self.assertRaisesRegex(ValueError, "did not return a redirect"):
            self.check()

    def test_wrong_bytes_with_correct_size(self):
        self.server.responses[CDN] = (200, None, b"x" * len(INSTALLER))
        with self.assertRaisesRegex(ValueError, "differs from the finalized asset"):
            self.check()

    def test_short_download(self):
        self.server.responses[CDN] = (200, None, INSTALLER[:-1])
        with self.assertRaisesRegex(ValueError, "differs from the finalized asset"):
            self.check()

    def test_oversize_download(self):
        self.server.responses[CDN] = (200, None, INSTALLER + b"x")
        with self.assertRaises(ValueError):
            self.check()

    def test_partial_response_with_identical_bytes(self):
        self.server.responses[CDN] = (206, None, INSTALLER)
        with self.assertRaisesRegex(ValueError, "did not return HTTP 200"):
            self.check()

    def test_retries_then_checks_other_aliases(self):
        attempts = []
        pauses = []

        def check(latest_url, _expected_url, _expected):
            alias = latest_url.rsplit("/", 1)[-1]
            attempts.append(alias)
            if alias == "first" or (alias == "second" and attempts.count(alias) == 1):
                raise ValueError("Test failure.")

        with redirect_stdout(StringIO()) as success, redirect_stderr(StringIO()):
            result = verify("v1.2.3", {"first": EXPECTED, "second": EXPECTED}, check, pauses.append)
        self.assertEqual(result, 1)
        self.assertEqual(attempts, ["first", "first", "first", "second", "second"])
        self.assertEqual(pauses, [5, 5, 5])
        self.assertIn("Verified v1.2.3 second", success.getvalue())


if __name__ == "__main__":
    unittest.main()
