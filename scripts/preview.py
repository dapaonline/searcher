#!/usr/bin/env python3
"""在浏览器里预览图形界面（使用 app/ui/mock.js 的模拟后端）。

与 `python3 -m http.server` 的区别：响应带 `Cache-Control: no-store`，
改了 app.js / style.css 后刷新页面就能看到，不会用到浏览器缓存的旧文件。

用法：python3 scripts/preview.py [端口]，然后打开 http://127.0.0.1:8799/
"""

import functools
import http.server
import pathlib
import sys

UI_DIR = pathlib.Path(__file__).resolve().parent.parent / "app" / "ui"


class NoCacheHandler(http.server.SimpleHTTPRequestHandler):
    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8799
    handler = functools.partial(NoCacheHandler, directory=str(UI_DIR))
    with http.server.ThreadingHTTPServer(("127.0.0.1", port), handler) as server:
        print(f"预览地址：http://127.0.0.1:{port}/  （Ctrl+C 停止）")
        server.serve_forever()


if __name__ == "__main__":
    main()
