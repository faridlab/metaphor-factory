"""Loopback-only synthetic test app."""
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class App(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/redirect":
            self.send_response(302)
            self.send_header("Location", "https://outside.invalid/blocked?private=1")
            self.end_headers()
            return
        if self.path == "/favicon.ico":
            self.send_response(204)
            self.end_headers()
            return
        broken = self.path == "/broken"
        body = """<!doctype html><html lang=en><title>Sample</title>
        <label>Alias<input></label><button onclick="this.textContent='Saved'">Save</button>"""
        if broken:
            body = body.replace("<button", "<button disabled") + """
            <div style="width:800px">Wide</div><button></button>
            <script>console.error("fixture error")</script>"""
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.end_headers()
        self.wfile.write(body.encode())


ThreadingHTTPServer(("127.0.0.1", int(os.environ["FACTORY_PORT_START"])), App).serve_forever()
