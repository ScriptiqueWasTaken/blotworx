"""Execute the retail PC jigsaw Lua query. Run with DEM2_unpacked.exe as argv[1]."""

import hashlib
import json
import struct
import sys
from pathlib import Path

from unicorn import UC_ARCH_X86, UC_HOOK_CODE, UC_MODE_32, Uc
from unicorn.x86_const import UC_X86_REG_EAX, UC_X86_REG_EIP, UC_X86_REG_ESI, UC_X86_REG_ESP


EXE_SHA256 = "80fdf5ea01fdde0e0e640bb0bade4b8af6c90686ed78f51473870b734b8056cb"
SCRATCH = 0x20000000
ENTITY, LOOKUP, COMPONENTS, COMPONENT, ROOT = (SCRATCH + i * 0x100 for i in range(5))
EXIT = SCRATCH + 0x1000


def load_image(data):
    if hashlib.sha256(data).hexdigest() != EXE_SHA256:
        raise ValueError("Expected the verified Epic Mickey 2 PC unpacked image")
    pe, = struct.unpack_from("<I", data, 0x3C)
    count, = struct.unpack_from("<H", data, pe + 6)
    optional_size, = struct.unpack_from("<H", data, pe + 20)
    base, = struct.unpack_from("<I", data, pe + 24 + 28)
    size, = struct.unpack_from("<I", data, pe + 24 + 56)
    cpu = Uc(UC_ARCH_X86, UC_MODE_32)
    cpu.mem_map(base, (size + 0xFFF) & ~0xFFF)
    for index in range(count):
        section = pe + 24 + optional_size + index * 40
        _, rva, length, offset = struct.unpack_from("<4I", data, section + 8)
        cpu.mem_write(base + rva, data[offset:offset + length])
    cpu.mem_map(SCRATCH, 0x4000)
    return cpu


def query(cpu, painted, previous, *, handle=True, entity=True, component=True, root=True):
    def word(address):
        return struct.unpack("<I", cpu.mem_read(address, 4))[0]

    def put(address, value):
        cpu.mem_write(address, struct.pack("<I", value))

    # Own the foreign Lua VM, handle lookup, render root, and physics getter.
    # Execute all component admission, bit tests, x87 math and Lua push order.
    pushes = []
    def host(_cpu, address, _size, _data):
        args = cpu.reg_read(UC_X86_REG_ESP)
        pop = 0
        if address == 0x90CA30:
            put(word(args + 4), int(handle))
            pop = 4
        elif address == 0x90DFA0:
            cpu.reg_write(UC_X86_REG_EAX, ENTITY if entity else 0)
            pop = 4
        elif address == 0xA9FBD0:
            cpu.reg_write(UC_X86_REG_EAX, ROOT if root else 0)
        elif address == 0xB1EE40:
            cpu.reg_write(UC_X86_REG_EAX, 0x8000 if painted[word(args + 4)] else 0x16)
            pop = 4
        elif address == 0x90B970:
            pushes.append(f"{word(args + 4):08x}")
            pop = 4
        elif address not in (0x932180, 0x90B660):
            return
        cpu.reg_write(UC_X86_REG_ESP, args + 4 + pop)
        cpu.reg_write(UC_X86_REG_EIP, word(args))

    cpu.mem_write(0x14260FC, b"\x03")
    put(ENTITY + 0x4C, LOOKUP)
    put(ENTITY + 0x20, COMPONENTS)
    cpu.mem_write(LOOKUP + 3, b"\x00" if component else b"\xff")
    put(COMPONENTS, COMPONENT + 0x14)
    cpu.reg_write(UC_X86_REG_ESI, COMPONENT)
    cpu.emu_start(0xAA0244, 0xAA027F, count=32)
    initialized_previous = word(COMPONENT + 0xA8)
    if previous is not None:
        cpu.mem_write(COMPONENT + 0xA8, struct.pack("<f", previous))
    put(ROOT + 0xF8, len(painted))
    stack = SCRATCH + 0x3000
    put(stack, EXIT)
    put(stack + 4, SCRATCH)
    cpu.reg_write(UC_X86_REG_ESP, stack)
    hook = cpu.hook_add(UC_HOOK_CODE, host)
    try:
        cpu.emu_start(0xAA07E0, EXIT, count=10_000)
    finally:
        cpu.hook_del(hook)
    assert cpu.reg_read(UC_X86_REG_EAX) == len(pushes) == 2
    return {"initialized_previous": f"{initialized_previous:08x}", "returns_f32": pushes}


def main():
    cpu = load_image(Path(sys.argv[1]).read_bytes())
    cases = {
        "missing_handle": query(cpu, [], 0.5, handle=False),
        "unresolved_handle": query(cpu, [], 0.5, entity=False),
        "missing_component": query(cpu, [], 0.5, component=False),
        "missing_root": query(cpu, [], 0.5, root=False),
        "empty_root": query(cpu, [], None),
        "partly_painted": query(cpu, [True] * 8 + [False] * 3, None),
        "previous_snapshot": query(cpu, [True, False, True], 0.25),
    }
    print(json.dumps({"source_sha256": EXE_SHA256, "cases": cases}, indent=2))


if __name__ == "__main__":
    main()
