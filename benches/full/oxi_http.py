"""Loopback-only benchmark adapter, one Store.update transaction per request."""
from contextlib import nullcontext
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import sys
import threading

from pyoxigraph import QueryResultsFormat, RdfFormat, Store


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, *args):
        pass

    def reply(self, status, data=b""):
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        if data:
            self.send_header("Content-Type", "application/sparql-results+json")
        self.end_headers()
        if data:
            self.wfile.write(data)

    def do_GET(self):
        self.reply(200 if self.path == "/health" else 404)

    def do_POST(self):
        try:
            body = self.rfile.read(int(self.headers["Content-Length"]))
            if self.path == "/update":
                if self.headers["Content-Type"] == "application/n-quads":
                    store.load(body, format=RdfFormat.N_QUADS)
                else:
                    text = body.decode("utf8")
                    with writer:
                        store.update(text)
                self.reply(204)
            elif self.path == "/query":
                rows = store.query(body.decode("utf8"))
                self.reply(200, rows.serialize(format=QueryResultsFormat.JSON))
            else:
                self.reply(404)
        except Exception as exc:
            print(type(exc).__name__, file=sys.stderr)
            self.reply(500)


if __name__ == "__main__":
    writer = threading.Lock() if "--serial" in sys.argv else nullcontext()
    store = Store("rocks")
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, args=(.05,))
        thread.start()
        print(server.server_port, flush=True)
        sys.stdin.buffer.read(1)
        server.shutdown()
        thread.join()
    store.flush()
