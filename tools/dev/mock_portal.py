"""Mock campus portal used to rehearse the shipped esurfing-uplink binary's boot path.

Serves the four endpoints the real flow touches:
  /generate_204          -> 302 to the portal while "offline", 204 once "logged in"
  /qs/index_gz.jsp       -> sets JSESSIONID, returns a tiny page
  /common/image_code.jsp -> a real captcha JPEG (so OCR has a fair target)
  /ajax/login            -> accepts the first correct captcha, returns resultCode 0

Nothing here touches the real campus network.
"""
import http.server, socketserver, sys, os, json, urllib.parse

CAPTCHA = sys.argv[2] if len(sys.argv) > 2 else r"D:\dsh\re\cap\0.jpg"
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 18080
LABEL = os.environ.get("MOCK_CAPTCHA_LABEL", "nmew")

state = {"logged_in": False, "attempts": 0, "seen": []}


class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        sys.stderr.write("mock %s\n" % (fmt % args))

    def _send(self, code, body=b"", ctype="text/plain; charset=utf-8", extra=None):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        if body:
            self.wfile.write(body)

    def do_GET(self):
        path = urllib.parse.urlparse(self.path).path
        if path == "/generate_204":
            if state["logged_in"]:
                self._send(204)
            else:
                loc = "http://127.0.0.1:%d/qs/index_gz.jsp?wlanacip=183.3.151.148&wlanuserip=172.18.80.48" % PORT
                self._send(302, b"", extra={"Location": loc})
            return
        if path == "/qs/index_gz.jsp":
            body = b"<html><body>mock campus portal</body></html>"
            self._send(200, body, "text/html; charset=utf-8",
                       {"Set-Cookie": "JSESSIONID=MOCKSESSION1; Path=/"})
            return
        if path == "/__state":
            self._send(200, json.dumps(state).encode())
            return
        if path == "/common/image_code.jsp":
            with open(CAPTCHA, "rb") as f:
                img = f.read()
            self._send(200, img, "image/jpeg",
                       {"Set-Cookie": "JSESSIONID=MOCKSESSION1; Path=/"})
            return
        self._send(404, b"not found")

    def do_POST(self):
        path = urllib.parse.urlparse(self.path).path
        n = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(n).decode("utf-8", "replace")
        if path == "/ajax/login":
            form = urllib.parse.parse_qs(raw)
            state["attempts"] += 1
            state["seen"].append({"form_keys": sorted(form.keys()),
                                  "loginKey_len": len(form.get("loginKey", [""])[0]),
                                  "cookie": self.headers.get("Cookie", ""),
                                  "ctype": self.headers.get("Content-Type", "")})
            if not form.get("loginKey"):
                self._send(200, json.dumps({"resultCode": "11063000", "resultInfo": "验证码错误"}).encode())
                return
            state["logged_in"] = True
            self._send(200, json.dumps({"resultCode": "0", "resultInfo": ""}).encode())
            return
        self._send(404, b"not found")


if __name__ == "__main__":
    with socketserver.ThreadingTCPServer(("127.0.0.1", PORT), H) as srv:
        srv.allow_reuse_address = True
        sys.stderr.write("mock portal on 127.0.0.1:%d captcha=%s\n" % (PORT, CAPTCHA))
        srv.serve_forever()