"""Compare native Lua registration sites against Blotworx source dispatch."""

import argparse
import hashlib
import json
import re
import struct
from collections import defaultdict
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
ENGINE = ROOT / "src/blotworx"
NAME = r"[A-Za-z_][A-Za-z_0-9]*"
DIRECT_PC_REGISTRATION = re.compile(rb"\x68(.{4})\x68(.{4})\xe8(.{4})\x8b\xc8\xe8(.{4})", re.DOTALL)
PC_NAME_HELPER = 0x90DE90
PC_REGISTER_HELPER = 0x90C190
PC_SHA256 = "80fdf5ea01fdde0e0e640bb0bade4b8af6c90686ed78f51473870b734b8056cb"


def pc_registrations(binary):
    pe, = struct.unpack_from("<I", binary, 60)
    count, = struct.unpack_from("<H", binary, pe + 6)
    optional_bytes, = struct.unpack_from("<H", binary, pe + 20)
    base, = struct.unpack_from("<I", binary, pe + 52)
    section_table = pe + 24 + optional_bytes
    sections = {}
    for i in range(count):
        offset = section_table + i * 40
        section = binary[offset:offset + 8].rstrip(b"\0")
        _, address, size, raw = struct.unpack_from("<4I", binary, offset + 8)
        sections[section] = (base + address, raw, size)

    code, raw, code_size = sections[b".text"]
    raw_code = binary[raw:raw + code_size]
    functions = defaultdict(list)
    for match in DIRECT_PC_REGISTRATION.finditer(raw_code):
        address = code + match.start()
        function, name, name_offset, register_offset = struct.unpack(
            "<IIii", b"".join(match.groups())
        )
        if address + 15 + name_offset != PC_NAME_HELPER:
            continue
        if address + 22 + register_offset != PC_REGISTER_HELPER:
            continue
        if not code <= function < code + code_size:
            continue
        for section, (start, raw, size) in sections.items():
            if section not in (b".rdata", b".data") or not start <= name < start + size:
                continue
            offset = raw + name - start
            end = binary.find(b"\0", offset, min(raw + size, offset + 256))
            if end < 0:
                break
            value = binary[offset:end].decode("ascii", errors="replace")
            if re.fullmatch(NAME, value):
                functions[value].append({
                    "registration": hex(address), "callback": hex(function), "symbol": hex(name),
                })
            break
    return dict(functions)


def source_cases(path):
    source = (ENGINE / path).read_text(encoding="utf-8")
    cases = rf'^\s*("{NAME}"(?:\s*\|\s*"{NAME}")*)\s*=>'
    result = defaultdict(list)
    for match in re.finditer(cases, source, re.MULTILINE):
        line = source.count("\n", 0, match.start(1)) + 1
        for name in re.findall(NAME, match.group(1)):
            result[name].append({"file": f"src/blotworx/{path}", "line": line})
    return result


def inventory(names, registrations, cases):
    return {
        "indexed": len(names),
        "with_direct_site": len(registrations),
        "with_explicit_source_case": len(names & cases.keys()),
        "exports": [{
            "name": name,
            "registrations": registrations.get(name, []),
            "source_cases": cases.get(name, []),
        } for name in sorted(names)],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--em1-rel", required=True, type=Path)
    parser.add_argument("--em2-exe", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    wii_source = ROOT / "tools/blotworx/fixtures/native_lua_exports.json"
    wii = json.loads(wii_source.read_text(encoding="utf-8"))
    with args.em1_rel.open("rb") as stream:
        wii_hash = hashlib.file_digest(stream, "sha256").hexdigest()
    if wii_hash != wii["rel_sha256"]:
        parser.error("The EM1 REL differs from the indexed retail revision")
    pc_binary = args.em2_exe.read_bytes()
    if hashlib.sha256(pc_binary).hexdigest() != PC_SHA256:
        parser.error("The PC executable differs from the indexed retail revision")

    wii_sites = {record["name"]: record["registrations"] for record in wii["functions"]}
    declared_pc = {
        name for line in (ENGINE / "em2_native_api.txt").read_text().splitlines()
        if (name := line.strip()) and not name.startswith("#")
    }
    pc_sites = pc_registrations(pc_binary)
    result = {
        "scope": "Direct native registration evidence and lexical Rust dispatch references. A source case is not a behavioral verification. Shared Lua closures, computed registrations, constants, and metatables are outside the lexical count.",
        "em1_wii": {
            "retail_sha256": wii["rel_sha256"],
            **inventory(set(wii_sites), wii_sites, source_cases("scene/assets.rs")),
        },
        "em2_pc": {
            "retail_sha256": PC_SHA256,
            "new_direct_registrations": sorted(pc_sites.keys() - declared_pc),
            "declarations_requiring_other_site_patterns": sorted(declared_pc - pc_sites.keys()),
            **inventory(declared_pc | pc_sites.keys(), pc_sites, source_cases("scene/scene_event_runtime.rs")),
        },
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    for title in ("em1_wii", "em2_pc"):
        game = result[title]
        print(f"{title}: {game['indexed']} indexed, {game['with_direct_site']} direct, "
              f"{game['with_explicit_source_case']} explicit Rust dispatch references")


if __name__ == "__main__":
    main()
