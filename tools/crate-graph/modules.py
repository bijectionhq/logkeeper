#!/usr/bin/env python3
"""For each hub crate, which of its top-level modules (or root items) each consumer crate uses.

usage: python3 -I modules.py <workspace-root> [hub,hub,...] [crates.json]

Hubs default to every crate with at least one workspace dependent. A consumer is any workspace crate with a
normal or dev edge to the hub; its src/ tree is scanned for `hub::X` paths and `hub::{X, Y}` groups, where
`hub` is the alias the consumer imports it under. Also lists the hub's `pub mod`s no consumer names.
"""
import collections, glob, json, re, sys
root = sys.argv[1]
C = json.load(open(sys.argv[3] if len(sys.argv) > 3 else 'crates.json'))
if len(sys.argv) > 2 and sys.argv[2]:
    hubs = sys.argv[2].split(',')
else:
    hubs = sorted({p for c in C.values() for p in list(c['normal_int']) + list(c['dev_int'])})
src = {n: "\n".join(open(f, errors='ignore').read() for f in glob.glob(f"{root}/{c['dir']}/src/**/*.rs", recursive=True))
       for n, c in C.items()}
def uses(text, h):
    mods = set()
    for m in re.finditer(r'\b' + re.escape(h) + r'::(\{[^;]*?\};|[A-Za-z_][A-Za-z0-9_]*)', text, re.S):
        g = m.group(1)
        if g.startswith('{'):
            depth = 0; tok = ''; items = []
            for ch in g[1:]:
                if ch == '{': depth += 1
                elif ch == '}':
                    if depth == 0: break
                    depth -= 1
                elif ch == ',' and depth == 0: items.append(tok); tok = ''; continue
                if depth == 0 and ch not in '{}': tok += ch
            items.append(tok)
            for it in items:
                it = it.strip().split('::')[0].strip()
                if re.match(r'^[A-Za-z_]\w*$', it): mods.add(it)
        else: mods.add(g)
    return mods
for h in hubs:
    if not C[h]['lib_path']: continue
    cons = collections.defaultdict(set)
    for n, c in C.items():
        if n == h: continue
        dep = c['normal_int'].get(h) or c['dev_int'].get(h)
        if not dep: continue
        for alias in {dep['alias'].replace('-', '_'), C[h]['lib_name']}:
            for m in uses(src[n], alias): cons[m].add(n)
    lib = open(f"{root}/{C[h]['lib_path']}").read()
    decl = re.findall(r'^\s*pub(?:\([^)]*\))?\s+mod\s+(\w+)', lib, re.M)
    print(f"=== {h}: {len(decl)} pub mods, {len(cons)} distinct names used by consumers")
    for m, s in sorted(cons.items(), key=lambda x: (-len(x[1]), x[0])):
        print(f"  {m:32} {len(s):3}  {','.join(sorted(s))[:150]}")
    print("  pub mods with no consumer crate:", [d for d in decl if d not in cons])
