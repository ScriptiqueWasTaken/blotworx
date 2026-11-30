#!/usr/bin/env python3
"""Local HTTP server for Blotworx Engine WebAssembly build.

Serves web/dist/ (index.html, blotworx.js, blotworx.wasm) and optionally exposes
local Epic Mickey (EM1) and Epic Mickey 2 (EM2) retail directories with HTTP
byte-range support so Emscripten FS.createLazyFile streams assets on demand.
"""
import argparse
import hashlib
import http.server
import json
import os
import pathlib
import shutil
import socketserver
import subprocess
import threading
import urllib.parse

BIK_CACHE_DIR = pathlib.Path("target/web_bik_cache").resolve()
BIK_LOCKS: dict[str, threading.Lock] = {}
BIK_LOCKS_GUARD = threading.Lock()


def find_ffmpeg() -> str | None:
    local_app = os.environ.get("LOCALAPPDATA", "")
    if local_app:
        candidate = pathlib.Path(local_app) / "Blotworx Engine" / "runtime" / "ffmpeg-7.1" / "ffmpeg.exe"
        if candidate.is_file():
            return str(candidate)
    return shutil.which("ffmpeg")


def resolve_bik_path(root: pathlib.Path, requested: str) -> pathlib.Path | None:
    cleaned = requested.replace("\\", "/").strip().lstrip("/")
    if not cleaned:
        return None
    base_name = pathlib.Path(cleaned).name
    stem = base_name[:-4] if base_name.lower().endswith(".bik") else base_name
    want_lower = (stem + ".bik").lower()
    # Direct path check
    for rel in (cleaned, cleaned + ".bik", f"Movies/{base_name}", f"Movies/{stem}.bik", f"movies/{stem}.bik"):
        cand = root / rel
        if cand.is_file():
            return cand
    # Case-insensitive scan of Movies directory
    for movies_name in ("Movies", "movies", "Data/Movies"):
        mdir = root / movies_name
        if mdir.is_dir():
            for entry in mdir.rglob("*"):
                if entry.is_file() and entry.name.lower() == want_lower:
                    return entry
    return None


def transcode_bik_cached(bik_path: pathlib.Path, game: str) -> pathlib.Path | None:
    ffmpeg = find_ffmpeg()
    if not ffmpeg:
        return None
    BIK_CACHE_DIR.mkdir(parents=True, exist_ok=True)
    key = hashlib.sha1(f"{game}:{bik_path}:{bik_path.stat().st_size}".encode("utf-8")).hexdigest()[:16]
    out_mp4 = BIK_CACHE_DIR / f"{game}_{bik_path.stem}_{key}.mp4"
    with BIK_LOCKS_GUARD:
        lock = BIK_LOCKS.setdefault(str(out_mp4), threading.Lock())
    with lock:
        if out_mp4.is_file() and out_mp4.stat().st_size > 1024:
            return out_mp4
        tmp_mp4 = out_mp4.with_suffix(".tmp.mp4")
        cmd = [
            ffmpeg, "-y", "-hide_banner", "-loglevel", "error",
            "-i", str(bik_path),
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "23",
            "-pix_fmt", "yuv420p",
            "-vf", "scale='min(854,iw)':-2",
            "-c:a", "aac", "-b:a", "128k", "-ac", "2",
            "-movflags", "+faststart",
            str(tmp_mp4),
        ]
        res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if res.returncode != 0 or not tmp_mp4.is_file():
            # Retry video-only in case the Bink clip has no audio stream
            cmd_no_audio = [
                ffmpeg, "-y", "-hide_banner", "-loglevel", "error",
                "-i", str(bik_path),
                "-an",
                "-c:v", "libx264", "-preset", "ultrafast", "-crf", "23",
                "-pix_fmt", "yuv420p",
                "-vf", "scale='min(854,iw)':-2",
                "-movflags", "+faststart",
                str(tmp_mp4),
            ]
            res2 = subprocess.run(cmd_no_audio, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            if res2.returncode != 0 or not tmp_mp4.is_file():
                return None
        tmp_mp4.replace(out_mp4)
        return out_mp4


def collect_game_files(root: pathlib.Path, max_files: int = 50000):
    files = []
    if not root or not root.is_dir():
        return files
    for dirpath, _, filenames in os.walk(root):
        for fname in filenames:
            full = pathlib.Path(dirpath) / fname
            rel = full.relative_to(root).as_posix()
            try:
                size = full.stat().st_size
            except OSError:
                size = 0
            files.append([rel, size])
            if len(files) >= max_files:
                return files
    return files


class RangeHTTPRequestHandler(http.server.SimpleHTTPRequestHandler):
    dist_dir: pathlib.Path = pathlib.Path("web/dist")
    em1_dir: pathlib.Path | None = None
    em2_dir: pathlib.Path | None = None
    em1_files: list[str] = []
    em2_files: list[str] = []

    def end_headers(self):
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Cache-Control", "no-cache")
        super().end_headers()

    def _serve_file_with_range(self, file_path: pathlib.Path):
        if not file_path.is_file():
            self.send_error(404, "File not found")
            return
        size = file_path.stat().st_size
        ctype = self.guess_type(str(file_path))
        if file_path.suffix == ".wasm":
            ctype = "application/wasm"
        elif file_path.suffix == ".js":
            ctype = "application/javascript"
        range_hdr = self.headers.get("Range")
        if range_hdr and range_hdr.startswith("bytes="):
            spec = range_hdr[6:].split(",")[0].strip()
            start_s, _, end_s = spec.partition("-")
            start = int(start_s) if start_s else 0
            end = int(end_s) if end_s else size - 1
            end = min(end, size - 1)
            if start > end or start >= size:
                self.send_response(416)
                self.send_header("Content-Range", f"bytes */{size}")
                self.end_headers()
                return
            length = end - start + 1
            self.send_response(206)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
            self.send_header("Content-Length", str(length))
            self.end_headers()
            if self.command != "HEAD":
                with file_path.open("rb") as f:
                    f.seek(start)
                    rem = length
                    while rem > 0:
                        chunk = f.read(min(262144, rem))
                        if not chunk:
                            break
                        self.wfile.write(chunk)
                        rem -= len(chunk)
            return

        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(size))
        self.end_headers()
        if self.command != "HEAD":
            with file_path.open("rb") as f:
                while True:
                    chunk = f.read(262144)
                    if not chunk:
                        break
                    self.wfile.write(chunk)

    def _safe_join(self, root: pathlib.Path, rel: str) -> pathlib.Path | None:
        decoded = urllib.parse.unquote(rel).lstrip("/")
        candidate = (root / decoded).resolve()
        try:
            candidate.relative_to(root.resolve())
        except ValueError:
            return None
        return candidate

    def do_HEAD(self):
        self.do_GET()

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path
        if path == "/api/games":
            payload = json.dumps({
                "em1": {"files": self.em1_files} if self.em1_dir else None,
                "em2": {"files": self.em2_files} if self.em2_dir else None,
            }).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(payload)
            return

        if path == "/api/bik":
            qs = urllib.parse.parse_qs(parsed.query)
            game = (qs.get("game") or ["em1"])[0]
            fname = (qs.get("file") or [""])[0]
            root = self.em2_dir if game == "em2" else self.em1_dir
            if not root or not fname:
                self.send_error(404, "Movie not found")
                return
            bik = resolve_bik_path(root, fname)
            if not bik:
                self.send_error(404, f"Bink file not found: {fname}")
                return
            mp4 = transcode_bik_cached(bik, game)
            if not mp4:
                self.send_error(500, "Failed to transcode Bink video")
                return
            self._serve_file_with_range(mp4)
            return

        if path.startswith("/local-em1/") and self.em1_dir:
            target = self._safe_join(self.em1_dir, path[len("/local-em1/"):])
            if target:
                self._serve_file_with_range(target)
                return
            self.send_error(403)
            return

        if path.startswith("/local-em2/") and self.em2_dir:
            target = self._safe_join(self.em2_dir, path[len("/local-em2/"):])
            if target:
                self._serve_file_with_range(target)
                return
            self.send_error(403)
            return

        rel = "index.html" if path in ("", "/") else path.lstrip("/")
        target = self._safe_join(self.dist_dir, rel)
        if target and target.is_file():
            self._serve_file_with_range(target)
        else:
            self.send_error(404)


class ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main():
    ap = argparse.ArgumentParser(description="Serve Blotworx Engine Web build")
    ap.add_argument("--port", type=int, default=8088)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--dist", default="web/dist")
    ap.add_argument("--em1", default=None, help="Optional local EM1 DATA/files directory")
    ap.add_argument("--em2", default=None, help="Optional local EM2 install directory")
    args = ap.parse_args()

    RangeHTTPRequestHandler.dist_dir = pathlib.Path(args.dist).resolve()
    if args.em1:
        p = pathlib.Path(args.em1).resolve()
        if (p / "DATA/files").is_dir():
            p = p / "DATA/files"
        RangeHTTPRequestHandler.em1_dir = p
        RangeHTTPRequestHandler.em1_files = collect_game_files(p)
        print(f"Mounted local EM1: {p} ({len(RangeHTTPRequestHandler.em1_files)} files)")
    if args.em2:
        p = pathlib.Path(args.em2).resolve()
        RangeHTTPRequestHandler.em2_dir = p
        RangeHTTPRequestHandler.em2_files = collect_game_files(p)
        print(f"Mounted local EM2: {p} ({len(RangeHTTPRequestHandler.em2_files)} files)")

    server = ThreadingHTTPServer((args.host, args.port), RangeHTTPRequestHandler)
    print(f"Blotworx Web listening on http://{args.host}:{args.port}/")
    server.serve_forever()


if __name__ == "__main__":
    main()
