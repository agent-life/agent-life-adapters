"""A small mock of the sync service, for a tier with no cloud and no secrets.

It runs inside the lifecycle container, so it needs only the standard library and
no other module of the harness. It serves the routes that a sync and the approved
edits use, for one agent. All its data is in one folder, which the harness reads
and writes through the mount:

    port            the port, written when the service is ready
    requests.log    "METHOD path" of each request
    sync-<n>.alf    the body of each snapshot and delta; <n> is its sequence
    edits.json      the approved edits, written by the harness
    results.json    the results that the host sent

Usage: python3 mock_service.py FOLDER
"""

from __future__ import annotations

import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

FOLDER = Path()
LOCK = threading.Lock()


def read_list(name: str) -> list:
    path = FOLDER / name
    return json.loads(path.read_text(encoding="utf-8")) if path.is_file() else []


def write_list(name: str, value: list) -> None:
    """Replace the file in one step: the harness can read it at any time."""
    new = FOLDER / f"{name}.new"
    new.write_text(json.dumps(value), encoding="utf-8")
    new.replace(FOLDER / name)


class Handler(BaseHTTPRequestHandler):
    sequence = 0

    def log_message(self, *args) -> None:
        pass

    def answer(self, status: int, body: dict) -> None:
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def handle_request(self) -> None:
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        path = self.path.split("?")[0]
        route = (self.command, path.strip("/").split("/")[2:])
        with LOCK:
            with (FOLDER / "requests.log").open("a", encoding="utf-8") as log:
                log.write(f"{self.command} {path}\n")
            if (self.command, path) == ("POST", "/agents"):
                agent = json.loads(body)
                self.answer(201, {**agent, "created_at": "2026-01-01T00:00:00Z",
                                  "latest_sequence": 0})
            elif route in [("PUT", ["snapshot"]), ("POST", ["deltas"])]:
                self.store_sync("snapshot_id" if route[0] == "PUT" else "delta_id", body)
            elif route == ("GET", ["edits", "pending"]):
                done = {result["edit_id"] for result in read_list("results.json")}
                edits = [e for e in read_list("edits.json") if e["id"] not in done]
                self.answer(200, {"curation_enabled": True, "edits": edits, "more": False})
            elif route == ("POST", ["edits", "results"]):
                results = json.loads(body)["results"]
                write_list("results.json", read_list("results.json") + results)
                self.answer(200, {"recorded": [r["edit_id"] for r in results],
                                  "ignored": []})
            else:
                self.answer(404, {"error": "not_found", "detail": "unknown route"})

    do_GET = do_POST = do_PUT = handle_request

    def store_sync(self, id_field: str, body: bytes) -> None:
        Handler.sequence += 1
        n = Handler.sequence
        (FOLDER / f"sync-{n}.alf").write_bytes(body)
        self.answer(201, {id_field: f"00000000-0000-4000-8000-{n:012}",
                          "sequence": n, "size_bytes": len(body)})


def main() -> None:
    global FOLDER
    FOLDER = Path(sys.argv[1])
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    (FOLDER / "port").write_text(str(server.server_port), encoding="utf-8")
    sys.stdin.read()  # the harness closes it at the end of the stage


if __name__ == "__main__":
    main()
