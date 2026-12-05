#!/usr/bin/env python3
"""Blotworx EM2 MCP server: lets Claude build, run, script, capture and inspect
Epic Mickey 2 (PC) running on the Blotworx engine.

Standard library only. Speaks MCP (JSON-RPC 2.0, newline-delimited) over stdio.

Configuration (environment):
  BLOTWORX_REPO      Blotworx checkout (default: two folders above this file)
  BLOTWORX_EM2_DATA  EM2 PC install (default: common Steam paths)
  BLOTWORX_MCP_OUT   Output folder for captures/reports (default: <repo>/target/mcp)

Everything the engine writes lands in the output folder; original game files are
only ever read.
"""
import base64
import glob
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import time
import traceback
import zlib

SERVER_NAME = "blotworx-em2"
SERVER_VERSION = "0.1.0"
MAX_TEXT = 24000

REPO = os.path.abspath(os.environ.get("BLOTWORX_REPO") or os.path.join(os.path.dirname(__file__), "..", ".."))
OUT = os.path.abspath(os.environ.get("BLOTWORX_MCP_OUT") or os.path.join(REPO, "target", "mcp"))
EXE = os.path.join(REPO, "target", "debug", "blotworx.exe" if os.name == "nt" else "blotworx")
LOG_DIR = os.path.join(os.environ.get("LOCALAPPDATA", os.path.expanduser("~/.local/share")), "Blotworx Engine")
STEAM_GUESSES = [
    r"C:\Program Files (x86)\Steam\steamapps\common\Disney Epic Mickey 2",
    r"C:\Program Files\Steam\steamapps\common\Disney Epic Mickey 2",
    r"D:\SteamLibrary\steamapps\common\Disney Epic Mickey 2",
    r"C:\Games\Epic Mickey 2",
]
STATE = {"last_run": None, "game": None}


# --------------------------------------------------------------------------- helpers

def em2_root():
    root = os.environ.get("BLOTWORX_EM2_DATA")
    if root and os.path.isfile(os.path.join(root, "DEM2.exe")):
        return root
    for guess in STEAM_GUESSES:
        if os.path.isfile(os.path.join(guess, "DEM2.exe")):
            return guess
    raise ToolError("EM2 PC install not found. Set BLOTWORX_EM2_DATA to the folder with DEM2.exe.")


class ToolError(Exception):
    pass


def clip(text, limit=MAX_TEXT):
    text = text if isinstance(text, str) else json.dumps(text, indent=1, default=str)
    if len(text) <= limit:
        return text
    return text[:limit] + f"\n... [truncated {len(text) - limit} chars]"


def run(cmd, cwd=REPO, env=None, timeout=900):
    started = time.time()
    proc = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True,
                          encoding="utf-8", errors="replace", timeout=timeout)
    return proc.returncode, proc.stdout + proc.stderr, time.time() - started


def safe_name(name):
    name = re.sub(r"[^A-Za-z0-9_.-]+", "_", name or "run")[:60]
    return name or "run"


def get_path(data, path):
    """Dotted path with [n] indices, e.g. scene_events.world.sequences.load_errors[0]."""
    cur = data
    if not path:
        return cur
    for part in re.findall(r"[^.\[\]]+|\[\d+\]", path):
        if part.startswith("["):
            cur = cur[int(part[1:-1])]
        elif isinstance(cur, dict):
            if part not in cur:
                raise ToolError(f"No key '{part}'. Keys here: {sorted(cur)[:80]}")
            cur = cur[part]
        else:
            raise ToolError(f"Cannot index {type(cur).__name__} with '{part}'")
    return cur


def shape(value, depth=2):
    """Compact outline of a JSON value (keys, list lengths) for discovery."""
    if depth < 0:
        return "..."
    if isinstance(value, dict):
        return {k: shape(v, depth - 1) for k, v in list(value.items())[:60]}
    if isinstance(value, list):
        return f"list[{len(value)}]" if depth == 0 or not value else [shape(value[0], depth - 1), f"... {len(value)} items"]
    return value if not isinstance(value, str) or len(value) < 80 else value[:77] + "..."


# --------------------------------------------------------------------------- PAK archives

def pak_index(path):
    with open(path, "rb") as f:
        head = f.read(32)
        little = head[:4] == b"PAK "
        if not little and head[:4] != b" KAP":
            raise ToolError(f"{path} is not a PAK archive")
        e = "<" if little else ">"
        hdr, size = struct.unpack_from(e + "I", head, 12)[0], struct.unpack_from(e + "I", head, 16)[0]
        f.seek(hdr)
        table = f.read(size)
    count = struct.unpack_from(e + "I", table, 0)[0]
    strings = 4 + count * 24
    def s(off):
        end = table.index(b"\0", strings + off)
        return table[strings + off:end].decode("utf-8", "replace")
    offset = hdr + size
    members = []
    for i in range(count):
        a = 4 + i * 24
        usize, packed, aligned, folder, _tag, name = struct.unpack_from(e + "IIIIII", table, a)
        path_ = f"{s(folder)}/{s(name)}" if s(folder) else s(name)
        members.append({"path": path_, "size": usize, "packed": packed, "offset": offset})
        offset += aligned
    return members


def pak_read(path, member):
    with open(path, "rb") as f:
        f.seek(member["offset"])
        raw = f.read(member["packed"])
    return raw if member["size"] == member["packed"] else zlib.decompress(raw)


def pak_file(name):
    root = em2_root()
    name = name if name.lower().endswith(".pak") else name + ".pak"
    path = os.path.join(root, "packfiles", name)
    if not os.path.isfile(path):
        raise ToolError(f"No packfile {name}")
    return path


def find_member(pak_path, member_name):
    want = member_name.replace("\\", "/").lower()
    for m in pak_index(pak_path):
        p = m["path"].replace("\\", "/").lower()
        if p == want or p.endswith("/" + want) or os.path.basename(p) == want:
            return m
    raise ToolError(f"{member_name} not found in {os.path.basename(pak_path)}")


def strings_of(data, minimum=3):
    return [s.decode("latin-1") for s in re.findall(rb"[\x20-\x7e]{%d,}" % minimum, data)]


# --------------------------------------------------------------------------- PNG (for inline images)

def png_decode(path):
    d = open(path, "rb").read()
    i, idat, w = 8, b"", 0
    while i < len(d):
        n = struct.unpack(">I", d[i:i + 4])[0]
        t, c = d[i + 4:i + 8], d[i + 8:i + 8 + n]
        if t == b"IHDR":
            w, h, _bd, ct = struct.unpack(">IIBB", c[:10])
        elif t == b"IDAT":
            idat += c
        i += 12 + n
    raw = zlib.decompress(idat)
    bpp = 4 if ct == 6 else 3
    stride = w * bpp
    prev = bytearray(stride)
    rows, o = [], 0
    for _ in range(h):
        f = raw[o]; o += 1
        line = bytearray(raw[o:o + stride]); o += stride
        if f == 1:
            for x in range(bpp, stride): line[x] = (line[x] + line[x - bpp]) & 255
        elif f == 2:
            for x in range(stride): line[x] = (line[x] + prev[x]) & 255
        elif f == 3:
            for x in range(stride):
                a = line[x - bpp] if x >= bpp else 0
                line[x] = (line[x] + ((a + prev[x]) >> 1)) & 255
        elif f == 4:
            for x in range(stride):
                a = line[x - bpp] if x >= bpp else 0
                b = prev[x]; c = prev[x - bpp] if x >= bpp else 0
                p = a + b - c; pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(line); prev = line
    return w, h, bpp, rows


def png_encode_rgb(w, h, rows):
    def chunk(t, data):
        return struct.pack(">I", len(data)) + t + data + struct.pack(">I", zlib.crc32(t + data) & 0xffffffff)
    raw = b"".join(b"\0" + bytes(r) for r in rows)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))


def image_content(path, scale=0.5, crop=None):
    w, h, bpp, rows = png_decode(path)
    x0, y0, x1, y1 = crop if crop else (0, 0, w, h)
    x0, y0 = max(0, int(x0)), max(0, int(y0))
    x1, y1 = min(w, int(x1)), min(h, int(y1))
    step = max(1, round(1 / max(0.05, min(1.0, scale))))
    out = []
    for y in range(y0, y1, step):
        r = rows[y]
        out.append(b"".join(bytes(r[x * bpp:x * bpp + 3]) for x in range(x0, x1, step)))
    ow, oh = len(range(x0, x1, step)), len(out)
    data = png_encode_rgb(ow, oh, out)
    return {"type": "image", "data": base64.b64encode(data).decode(), "mimeType": "image/png"}


def mean_luminance(path):
    w, h, bpp, rows = png_decode(path)
    total = n = 0
    for y in range(0, h, 8):
        r = rows[y]
        for x in range(0, w * bpp, bpp * 8):
            total += 0.2126 * r[x] + 0.7152 * r[x + 1] + 0.0722 * r[x + 2]; n += 1
    return round(total / max(1, n) / 255, 3)


# --------------------------------------------------------------------------- input scripting

def build_frames(actions, until_tick):
    """High-level actions -> per-tick playback frames (60 Hz simulation ticks)."""
    frames = []
    def blank():
        return {"input": {"movement": [0.0, 0.0], "camera_stick": [0.0, 0.0], "camera_delta": [0.0, 0.0],
                          "jump_pressed": False, "jump_held": False}}
    for act in actions or []:
        kind = act.get("do")
        ticks = int(act.get("ticks", 1 if kind in ("jump", "use", "spin", "answer") else 30))
        for i in range(max(1, ticks)):
            f = blank()
            if kind == "wait":
                pass
            elif kind == "move":
                f["input"]["movement"] = [float(act.get("right", 0)), float(act.get("forward", 1))]
            elif kind == "camera":
                f["input"]["camera_stick"] = [float(act.get("x", 0)), float(act.get("y", 0))]
            elif kind == "jump":
                f["input"]["jump_pressed"] = i == 0
                f["input"]["jump_held"] = True
            elif kind == "use":
                f["interact_pressed"] = i == 0
            elif kind == "spin":
                f["spin_pressed"] = i == 0
            elif kind in ("paint", "thinner"):
                f[kind] = True
                f["aim"] = [float(act.get("aim_x", 0.5)), float(act.get("aim_y", 0.45))]
            elif kind == "answer":
                f["dialogue_choice"] = int(act.get("choice", 0))
            else:
                raise ToolError(f"Unknown action '{kind}'. Use wait, move, camera, jump, use, spin, paint, thinner, answer.")
            if kind == "move" and act.get("jump") and i == 0:
                f["input"]["jump_pressed"] = True
            frames.append(f)
    while len(frames) < until_tick + 2:
        frames.append(blank())
    return frames


# --------------------------------------------------------------------------- engine runs

def ensure_exe():
    if not os.path.isfile(EXE):
        raise ToolError("Engine not built yet. Call blotworx_build first.")


def diagnose(level, tick, name=None, start_at=None, env=None, actions=None, dump=None, timeout=900):
    ensure_exe()
    os.makedirs(OUT, exist_ok=True)
    name = safe_name(name or f"{level}_{tick}")
    png = os.path.join(OUT, name + ".png")
    for stale in (png, png[:-4] + ".runtime.json"):
        if os.path.exists(stale):
            os.remove(stale)
    cmd = [EXE, "diagnose", "--data", em2_root(), "--level", level, "--shared-playtest",
           "--capture", png, "--capture-tick", str(int(tick))]
    if actions:
        playback = os.path.join(OUT, name + ".playback.json")
        with open(playback, "w") as f:
            json.dump({"level": level, "frames": build_frames(actions, int(tick))}, f)
        cmd += ["--input-playback", playback]
    full_env = dict(os.environ)
    full_env.setdefault("RUST_LOG", "warn,blotworx=info")
    if start_at:
        full_env["BLOTWORX_EM2_START_AT"] = ",".join(str(float(v)) for v in start_at)
    if dump is not None:
        full_env["BLOTWORX_ENTITY_DUMP"] = f"{os.path.join(OUT, name + '.entities.json')};{dump}"
    for k, v in (env or {}).items():
        full_env[str(k)] = str(v)
    code, output, secs = run(cmd, env=full_env, timeout=timeout)
    with open(os.path.join(OUT, name + ".log"), "w", encoding="utf-8") as f:
        f.write(output)
    report_path = png[:-4] + ".runtime.json"
    STATE["last_run"] = {"name": name, "png": png, "report": report_path, "log": os.path.join(OUT, name + ".log"),
                         "entities": os.path.join(OUT, name + ".entities.json"), "level": level, "tick": tick}
    return code, output, secs


def load_report(name=None):
    run_ = STATE["last_run"] if not name else {"report": os.path.join(OUT, safe_name(name) + ".runtime.json")}
    if not run_ or not os.path.isfile(run_["report"]):
        raise ToolError("No runtime report yet. Run em2_capture or em2_run_script first.")
    with open(run_["report"], encoding="utf-8") as f:
        return json.load(f)


def summarize(report, output):
    world = (report.get("scene_events") or {}).get("world") or {}
    seq = world.get("sequences") or {}
    play = report.get("shared_controller_playtest") or {}
    errors = [l for l in output.splitlines() if " ERROR " in l][:12]
    lua_errors = [e.get("error", e) if isinstance(e, dict) else e for e in (world.get("source_errors") or [])][:10]
    return {
        "level_state": report.get("startup_state"),
        "player_position": play.get("position"),
        "player_ticks": play.get("ticks"),
        "runtime_error": report.get("runtime_error"),
        "scene_halted": (report.get("scene_events") or {}).get("error"),
        "script_errors": lua_errors,
        "log_errors": errors,
        "hud": report.get("authored_hud"),
        "hud_cursor_path": report.get("hud_cursor_path"),
        "dialogue_active": seq.get("active"),
        "dialogue": seq.get("playtest_dialogue"),
        "fade": (world.get("hud") or {}).get("fade", {}).get("faded"),
        "abilities": ((world.get("abilities") or {}).get("state") or {}).get("containers", [{}])[0].get("status"),
    }


# --------------------------------------------------------------------------- tools

TOOLS = {}


def tool(name, description, properties=None, required=None):
    def wrap(fn):
        TOOLS[name] = {"fn": fn, "spec": {"name": name, "description": description, "inputSchema": {
            "type": "object", "properties": properties or {}, "required": required or []}}}
        return fn
    return wrap


S_LEVEL = {"type": "string", "description": "Level descriptor and state, e.g. MeanStreet_South.visit2 (see em2_list_levels)"}
S_TICK = {"type": "integer", "description": "Simulation tick to capture at (60/s). Frames before ~900 are often black (fade-in)."}
S_START = {"type": "array", "items": {"type": "number"}, "description": "Optional [x,y,z] start position for Mickey"}
S_ENV = {"type": "object", "description": "Extra environment variables, e.g. {\"BLOTWORX_EM2_POST\":\"0\"}"}
S_ACTIONS = {"type": "array", "items": {"type": "object"}, "description": (
    "Scripted input, in order, one entry per action: {do: wait|move|camera|jump|use|spin|paint|thinner|answer, ticks}. "
    "move: right/forward in -1..1 (+jump:true). camera: x/y stick. paint/thinner: aim_x/aim_y in 0..1 screen space. "
    "answer: choice index. Unscripted ticks are idle.")}
S_IMAGE = {"type": "boolean", "description": "Return the frame inline (default true)"}
S_SCALE = {"type": "number", "description": "Inline image scale 0.05..1 (default 0.5)"}
S_CROP = {"type": "array", "items": {"type": "number"}, "description": "Optional crop [x0,y0,x1,y1] in full-resolution pixels"}


@tool("blotworx_status", "Repo branch and changes, engine build state, EM2 install, running game, log locations.")
def t_status(_):
    _, branch, _ = run(["git", "rev-parse", "--abbrev-ref", "HEAD"])
    _, changes, _ = run(["git", "status", "--short"])
    exe = os.path.isfile(EXE)
    try:
        root = em2_root()
    except ToolError as e:
        root = str(e)
    game = STATE["game"]
    return {"repo": REPO, "branch": branch.strip(), "changes": changes.strip().splitlines(),
            "engine": EXE if exe else "not built", "engine_built": time.ctime(os.path.getmtime(EXE)) if exe else None,
            "em2_install": root, "output_dir": OUT, "logs": LOG_DIR,
            "interactive_game": None if not game else {"pid": game.pid, "running": game.poll() is None}}


@tool("blotworx_build", "Build the engine (cargo build --locked --bin blotworx). Incremental builds take ~1-2 min. Fails if the game is running.",
      {"profile": {"type": "string", "enum": ["dev", "release-fast", "release"], "description": "Cargo profile (default dev)"}})
def t_build(args):
    profile = args.get("profile", "dev")
    cmd = ["cargo", "build", "--locked", "--bin", "blotworx"] + ([] if profile == "dev" else ["--profile", profile])
    code, out, secs = run(cmd, timeout=1800)
    errors = [l for l in out.splitlines() if l.startswith("error")]
    tail = "\n".join(out.strip().splitlines()[-25:])
    return {"ok": code == 0, "seconds": round(secs, 1), "errors": errors[:20], "tail": tail}


@tool("blotworx_check", "Fast type-check (cargo check) of the engine library without linking.")
def t_check(_):
    code, out, secs = run(["cargo", "check", "--locked", "--lib", "--message-format", "short"], timeout=1800)
    lines = [l for l in out.splitlines() if ("error" in l or "warning: unused" in l)]
    return {"ok": code == 0, "seconds": round(secs, 1), "diagnostics": lines[:60]}


@tool("blotworx_test", "Run engine unit tests matching a filter (cargo test --lib <filter>). Slow on first run.",
      {"filter": {"type": "string", "description": "Test name filter"}}, ["filter"])
def t_test(args):
    code, out, secs = run(["cargo", "test", "--locked", "--lib", args["filter"]], timeout=3600)
    return {"ok": code == 0, "seconds": round(secs, 1), "tail": "\n".join(out.strip().splitlines()[-40:])}


@tool("em2_list_levels", "List EM2 level descriptors and their states (for --level) from levels.pak.",
      {"filter": {"type": "string", "description": "Case-insensitive substring filter"}})
def t_levels(args):
    path = pak_file("levels")
    filt = (args.get("filter") or "").lower()
    out = {}
    for m in pak_index(path):
        if not m["path"].lower().endswith(".lvlc"):
            continue
        level = os.path.splitext(os.path.basename(m["path"]))[0]
        if filt and filt not in level.lower():
            continue
        states = sorted({s for s in strings_of(pak_read(path, m)) if re.fullmatch(r"[A-Za-z0-9_]+\.[A-Za-z0-9_]+", s)
                         and s.split(".", 1)[0].lower() == level.lower()})
        out[level] = [s.split(".", 1)[1] for s in states] or ["(default)"]
    return out


@tool("em2_capture", "Run EM2 headless to a tick (optionally with scripted input and a start position), "
      "returning the frame and a gameplay summary (player, HUD, dialogue, script errors).",
      {"level": S_LEVEL, "tick": S_TICK, "name": {"type": "string", "description": "Run name (files in output dir)"},
       "start_at": S_START, "actions": S_ACTIONS, "env": S_ENV, "image": S_IMAGE, "scale": S_SCALE, "crop": S_CROP},
      ["level"])
def t_capture(args):
    tick = int(args.get("tick", 960))
    code, output, secs = diagnose(args["level"], tick, args.get("name"), args.get("start_at"), args.get("env"), args.get("actions"))
    run_ = STATE["last_run"]
    result = {"exit_code": code, "seconds": round(secs, 1), "run": run_["name"], "files": run_}
    if os.path.isfile(run_["report"]):
        result["summary"] = summarize(load_report(), output)
    else:
        result["log_tail"] = "\n".join(output.strip().splitlines()[-30:])
    content = [{"type": "text", "text": clip(result)}]
    if os.path.isfile(run_["png"]):
        result["mean_luminance"] = mean_luminance(run_["png"])
        content[0]["text"] = clip(result)
        if args.get("image", True):
            content.append(image_content(run_["png"], float(args.get("scale", 0.5)), args.get("crop")))
    return content


@tool("em2_frame", "Return a previous capture's frame (optionally cropped/scaled).",
      {"name": {"type": "string", "description": "Run name (default: last run)"}, "scale": S_SCALE, "crop": S_CROP})
def t_frame(args):
    png = os.path.join(OUT, safe_name(args["name"]) + ".png") if args.get("name") else (STATE["last_run"] or {}).get("png")
    if not png or not os.path.isfile(png):
        raise ToolError("No such capture")
    return [image_content(png, float(args.get("scale", 0.75)), args.get("crop"))]


@tool("em2_report", "Query a run's .runtime.json. No path: top-level outline. Path: dotted keys with [n] indices, "
      "e.g. scene_events.world.sequences, gamebryo_cameras via scene_events.world.gamebryo_cameras.model_actors.",
      {"path": {"type": "string"}, "name": {"type": "string", "description": "Run name (default: last run)"},
       "depth": {"type": "integer", "description": "Outline depth when the value is large (default 2)"},
       "grep": {"type": "string", "description": "Only list entries whose JSON contains this text (lists/dicts)"}})
def t_report(args):
    value = get_path(load_report(args.get("name")), args.get("path", ""))
    grep = args.get("grep")
    if grep:
        g = grep.lower()
        if isinstance(value, list):
            value = [v for v in value if g in json.dumps(v, default=str).lower()]
        elif isinstance(value, dict):
            value = {k: v for k, v in value.items() if g in (k + json.dumps(v, default=str)).lower()}
    text = json.dumps(value, indent=1, default=str)
    if len(text) > MAX_TEXT and not grep:
        return {"note": "Large value; outline shown. Narrow with path or grep.", "outline": shape(value, int(args.get("depth", 2)))}
    return clip(text)


@tool("em2_entities", "Dump live entities whose name contains a filter (all components and properties) at load, "
      "optionally only those with a component class. Returns a compact list; use em2_entity for one in full.",
      {"level": S_LEVEL, "filter": {"type": "string", "description": "Name substring ('' for all)"},
       "component": {"type": "string", "description": "Only entities with this component class, e.g. UsableComponent"},
       "near": {"type": "array", "items": {"type": "number"}, "description": "Optional [x,y,z,radius]"},
       "refresh": {"type": "boolean", "description": "Re-run the dump instead of using the cached one"}},
      ["level"])
def t_entities(args):
    filt = args.get("filter", "")
    name = "entities_" + safe_name(args["level"])
    path = os.path.join(OUT, name + ".entities.json")
    if not os.path.isfile(path) or args.get("refresh"):
        diagnose(args["level"], 5, name, dump="")
    rows = json.load(open(path, encoding="utf-8"))
    out = []
    near = args.get("near")
    for e in rows:
        if filt.lower() not in e["entity"].lower():
            continue
        classes = [c["class"] for c in e["components"]]
        if args.get("component") and args["component"] not in classes:
            continue
        if near:
            d = sum((e["position"][i] - near[i]) ** 2 for i in range(3)) ** 0.5
            if d > near[3]:
                continue
        out.append({"owner": e["owner"], "name": e["entity"], "pos": [round(v, 2) for v in e["position"]],
                    "hidden": e["hidden"], "model": e.get("model"), "components": classes})
    return {"count": len(out), "entities": out[:400]}


@tool("em2_entity", "Full components/properties for one entity (by owner index or exact/partial name) from the last entity dump.",
      {"level": S_LEVEL, "owner": {"type": "integer"}, "name": {"type": "string"},
       "component": {"type": "string", "description": "Only this component class"}}, ["level"])
def t_entity(args):
    path = os.path.join(OUT, "entities_" + safe_name(args["level"]) + ".entities.json")
    if not os.path.isfile(path):
        diagnose(args["level"], 5, "entities_" + safe_name(args["level"]), dump="")
    rows = json.load(open(path, encoding="utf-8"))
    hits = [e for e in rows if ("owner" in args and e["owner"] == args["owner"])
            or (args.get("name") and args["name"].lower() in e["entity"].lower())]
    if not hits:
        raise ToolError("No matching entity")
    if args.get("component"):
        for e in hits:
            e["components"] = [c for c in e["components"] if c["class"] == args["component"]]
    return clip(hits[:5])


@tool("em2_logs", "Read engine logs: errors (deduplicated WARN/ERROR), session (full log), previous, or the last diagnose run.",
      {"which": {"type": "string", "enum": ["errors", "session", "previous", "previous_errors", "run"]},
       "grep": {"type": "string"}, "tail": {"type": "integer", "description": "Last N lines (default 200)"}})
def t_logs(args):
    which = args.get("which", "errors")
    files = {"errors": "blotworx-errors.log", "session": "blotworx.log", "previous": "blotworx-previous.log",
             "previous_errors": "blotworx-errors-previous.log"}
    path = (STATE["last_run"] or {}).get("log") if which == "run" else os.path.join(LOG_DIR, files[which])
    if not path or not os.path.isfile(path):
        raise ToolError(f"No {which} log at {path}")
    lines = open(path, encoding="utf-8", errors="replace").read().splitlines()
    if args.get("grep"):
        g = args["grep"].lower()
        lines = [l for l in lines if g in l.lower()]
    lines = lines[-int(args.get("tail", 200)):]
    return {"file": path, "modified": time.ctime(os.path.getmtime(path)), "lines": clip("\n".join(lines))}


@tool("em2_launch", "Start EM2 interactively in a window for the user to play (detached). Stops any game this server started.",
      {"level": S_LEVEL, "start_at": S_START, "env": S_ENV}, ["level"])
def t_launch(args):
    ensure_exe()
    t_stop({})
    env = dict(os.environ)
    if args.get("start_at"):
        env["BLOTWORX_EM2_START_AT"] = ",".join(str(float(v)) for v in args["start_at"])
    for k, v in (args.get("env") or {}).items():
        env[str(k)] = str(v)
    flags = 0x00000010 if os.name == "nt" else 0  # CREATE_NEW_CONSOLE
    STATE["game"] = subprocess.Popen([EXE, "--data", em2_root(), "--level", args["level"], "--shared-playtest"],
                                     cwd=REPO, env=env, creationflags=flags)
    return {"started": True, "pid": STATE["game"].pid, "logs": LOG_DIR}


@tool("em2_stop", "Stop the interactive game (and any stray engine processes).")
def t_stop(_):
    stopped = []
    game = STATE["game"]
    if game and game.poll() is None:
        game.kill(); stopped.append(game.pid)
    STATE["game"] = None
    if os.name == "nt":
        subprocess.run(["taskkill", "/F", "/IM", os.path.basename(EXE)], capture_output=True)
    return {"stopped": stopped}


@tool("em2_pak_list", "List members of an EM2 packfile (packfiles/<pak>.pak), optionally filtered.",
      {"pak": {"type": "string"}, "filter": {"type": "string"}}, ["pak"])
def t_pak_list(args):
    filt = (args.get("filter") or "").lower()
    rows = [f'{m["path"]}  ({m["size"]} B)' for m in pak_index(pak_file(args["pak"])) if filt in m["path"].lower()]
    return {"count": len(rows), "members": rows[:600]}


@tool("em2_pak_find", "Find which packfiles contain a member whose path contains the text (index only, fast).",
      {"text": {"type": "string"}, "limit": {"type": "integer"}}, ["text"])
def t_pak_find(args):
    text, hits = args["text"].lower(), []
    for path in sorted(glob.glob(os.path.join(em2_root(), "packfiles", "*.pak"))):
        try:
            for m in pak_index(path):
                if text in m["path"].lower():
                    hits.append(f'{os.path.basename(path)}: {m["path"]}')
        except Exception:
            continue
        if len(hits) >= int(args.get("limit", 200)):
            break
    return {"count": len(hits), "hits": hits}


@tool("em2_pak_extract", "Extract one packfile member (decompressed) into the output dir; returns its path.",
      {"pak": {"type": "string"}, "member": {"type": "string"}}, ["pak", "member"])
def t_pak_extract(args):
    pak = pak_file(args["pak"])
    m = find_member(pak, args["member"])
    dest = os.path.join(OUT, "extracted", os.path.basename(args["pak"]).replace(".pak", ""), m["path"].replace("/", os.sep))
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    with open(dest, "wb") as f:
        f.write(pak_read(pak, m))
    return {"path": dest, "bytes": m["size"]}


@tool("em2_lua_strings", "Constants (strings) of a compiled EM2 Lua script: function names, globals, called APIs, messages. "
      "Give the script name (e.g. Prefab_ExitBuildingCamera.lua) and optionally a pak; otherwise common script paks are searched.",
      {"script": {"type": "string"}, "pak": {"type": "string"},
       "around": {"type": "string", "description": "Only show constants near this text (±60)"}}, ["script"])
def t_lua(args):
    paks = [args["pak"]] if args.get("pak") else None
    if not paks:
        paks = [os.path.basename(p) for p in glob.glob(os.path.join(em2_root(), "packfiles", "*.pak"))]
        paks.sort(key=lambda p: (0 if re.search(r"main|shared|script|global", p, re.I) else 1, p))
    for pak in paks:
        try:
            path = pak_file(pak)
            m = find_member(path, args["script"])
        except Exception:
            continue
        s = strings_of(pak_read(path, m))
        if args.get("around"):
            idx = [i for i, v in enumerate(s) if args["around"].lower() in v.lower()]
            s = sorted({j for i in idx for j in range(max(0, i - 60), min(len(s), i + 60))})
            s = [strings_of(pak_read(path, m))[j] for j in s]
        return {"pak": pak, "member": m["path"], "constants": s[:1500]}
    raise ToolError("Script not found in packfiles")


@tool("em2_lua_find", "Find compiled Lua scripts (in packfiles matching pak_filter) whose constants mention the text, "
      "e.g. a function or API name.",
      {"text": {"type": "string"}, "pak_filter": {"type": "string", "description": "Packfile name substring (default: the level's main/shared/scripting paks)"}},
      ["text"])
def t_lua_find(args):
    text = args["text"].encode()
    filt = (args.get("pak_filter") or "").lower()
    hits = []
    for path in sorted(glob.glob(os.path.join(em2_root(), "packfiles", "*.pak"))):
        base = os.path.basename(path).lower()
        if filt and filt not in base:
            continue
        if not filt and not re.search(r"(main|shared|scripting|global)", base):
            continue
        try:
            for m in pak_index(path):
                if m["path"].lower().endswith(".lua") and m["size"] < 4_000_000 and text in pak_read(path, m):
                    hits.append(f"{os.path.basename(path)}: {m['path']}")
        except Exception:
            continue
        if len(hits) > 80:
            break
    return {"count": len(hits), "hits": sorted(set(hits))}


@tool("em2_globals", "Story globals from a run report (values changed from their defaults), optionally filtered.",
      {"filter": {"type": "string"}, "name": {"type": "string", "description": "Run name (default last)"}})
def t_globals(args):
    g = load_report(args.get("name")).get("global_state") or {}
    rows = g.get("modified") or []
    f = (args.get("filter") or "").lower()
    return [r for r in rows if f in r.get("name", "").lower()]


@tool("em2_conversations", "Conversation/sequence state from a run report: loaded sequences, load errors, active dialogue.",
      {"name": {"type": "string"}})
def t_conv(args):
    seq = ((load_report(args.get("name")).get("scene_events") or {}).get("world") or {}).get("sequences") or {}
    return clip(seq)


@tool("em2_compare", "Side-by-side of two captures (same crop) for before/after checks.",
      {"a": {"type": "string"}, "b": {"type": "string"}, "crop": S_CROP, "scale": S_SCALE}, ["a", "b"])
def t_compare(args):
    out = [{"type": "text", "text": f"left: {args['a']}   right: {args['b']}"}]
    for n in (args["a"], args["b"]):
        png = os.path.join(OUT, safe_name(n) + ".png")
        if not os.path.isfile(png):
            raise ToolError(f"No capture {n}")
        out.append(image_content(png, float(args.get("scale", 0.5)), args.get("crop")))
    return out


@tool("blotworx_grep", "Search the engine source (ripgrep-style regex over src/ and crates/).",
      {"pattern": {"type": "string"}, "glob": {"type": "string", "description": "File glob, default *.rs"}}, ["pattern"])
def t_grep(args):
    rx = re.compile(args["pattern"])
    pat = args.get("glob", "*.rs")
    hits = []
    for base in ("src", "crates"):
        for path in glob.glob(os.path.join(REPO, base, "**", pat), recursive=True):
            try:
                for n, line in enumerate(open(path, encoding="utf-8", errors="replace"), 1):
                    if rx.search(line):
                        hits.append(f"{os.path.relpath(path, REPO)}:{n}: {line.strip()[:200]}")
            except OSError:
                continue
            if len(hits) > 300:
                break
    return {"count": len(hits), "hits": hits[:300]}


@tool("blotworx_env_flags", "List the BLOTWORX_* environment switches the engine reads (from source), with where they're used.")
def t_flags(_):
    found = {}
    for path in glob.glob(os.path.join(REPO, "src", "**", "*.rs"), recursive=True):
        for n, line in enumerate(open(path, encoding="utf-8", errors="replace"), 1):
            for flag in re.findall(r'"(BLOTWORX_[A-Z0-9_]+)"', line):
                found.setdefault(flag, f"{os.path.relpath(path, REPO)}:{n}")
    return dict(sorted(found.items()))


# --------------------------------------------------------------------------- MCP plumbing

def respond(msg_id, result=None, error=None):
    msg = {"jsonrpc": "2.0", "id": msg_id}
    if error is not None:
        msg["error"] = error
    else:
        msg["result"] = result
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


def handle(msg):
    method, msg_id = msg.get("method"), msg.get("id")
    if method == "initialize":
        version = (msg.get("params") or {}).get("protocolVersion", "2024-11-05")
        respond(msg_id, {"protocolVersion": version, "capabilities": {"tools": {}},
                         "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
                         "instructions": "Drive Epic Mickey 2 on the Blotworx engine: blotworx_build, then em2_capture "
                                         "(with actions/start_at) to play and see results, em2_report/em2_entities/em2_logs "
                                         "to inspect, em2_lua_* and em2_pak_* to read original game data."})
    elif method == "tools/list":
        respond(msg_id, {"tools": [t["spec"] for t in TOOLS.values()]})
    elif method == "tools/call":
        params = msg.get("params") or {}
        entry = TOOLS.get(params.get("name"))
        if not entry:
            respond(msg_id, error={"code": -32602, "message": f"Unknown tool {params.get('name')}"})
            return
        try:
            result = entry["fn"](params.get("arguments") or {})
            content = result if isinstance(result, list) and result and isinstance(result[0], dict) and "type" in result[0] \
                else [{"type": "text", "text": clip(result)}]
            respond(msg_id, {"content": content, "isError": False})
        except ToolError as e:
            respond(msg_id, {"content": [{"type": "text", "text": str(e)}], "isError": True})
        except subprocess.TimeoutExpired:
            respond(msg_id, {"content": [{"type": "text", "text": "Timed out"}], "isError": True})
        except Exception:
            respond(msg_id, {"content": [{"type": "text", "text": traceback.format_exc()[-4000:]}], "isError": True})
    elif method == "ping":
        respond(msg_id, {})
    elif msg_id is not None:
        respond(msg_id, error={"code": -32601, "message": f"Method not found: {method}"})


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        for item in (msg if isinstance(msg, list) else [msg]):
            handle(item)


if __name__ == "__main__":
    main()
