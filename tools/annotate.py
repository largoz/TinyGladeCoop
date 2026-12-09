"""Annotated disassembly of one function: every instruction with its innermost inlined
function (DWARF names carry generic arguments) and source line.

usage: python3 -I tools/annotate.py <exe> <start-hex> <size-hex>
needs: objdump, llvm-symbolizer
"""
import subprocess, sys

exe, start, size = sys.argv[1], int(sys.argv[2], 16), int(sys.argv[3], 16)
dis = subprocess.run(["objdump", "-d", "-C", "--no-show-raw-insn", f"--start-address={start}",
                      f"--stop-address={start + size}", exe], capture_output=True, text=True).stdout
rows = []
for line in dis.splitlines():
    parts = line.split("\t")
    head = parts[0].strip()
    if head.endswith(":") and len(parts) >= 2:
        try:
            addr = int(head[:-1], 16)
        except ValueError:
            continue
        rows.append((addr, "\t".join(parts[1:]).strip()))
query = "\n".join(hex(a) for a, _ in rows) + "\n"
out = subprocess.run(["llvm-symbolizer", f"--obj={exe}", "--inlining", "--functions=linkage"],
                     input=query, capture_output=True, text=True).stdout
blocks = [b for b in out.split("\n\n") if b.strip()]
last = None
for (addr, ins), block in zip(rows, blocks):
    lines = block.strip().splitlines()
    fn = lines[0] if lines else "?"
    loc = lines[1].rsplit("/", 1)[-1] if len(lines) > 1 else "?"
    tag = f"{fn.split('::h')[0][-70:]} @ {loc}"
    if tag != last:
        print(f"    ; {tag}")
        last = tag
    print(f"  {addr:x}: {ins}")
