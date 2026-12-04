#!/usr/bin/env python3
"""Count source references behind every internal crate edge, and the items each edge uses.

usage: python3 -I usage.py <workspace-root> [crates.json] [edges.json]

For each workspace edge `a -> b` (normal, dev, build), counts `b::X` paths in a's src/ tree and build.rs,
where `b` is the alias a imports b under (or b's lib name). Prints the zero-reference normal edges (declared
but unused) and the thin ones (<= 3 references). Writes edges.json.
"""
import collections, glob, json, re, sys
root = sys.argv[1]
C = json.load(open(sys.argv[2] if len(sys.argv) > 2 else 'crates.json'))
out = sys.argv[3] if len(sys.argv) > 3 else 'edges.json'
src = {}
for n, c in C.items():
    fs = glob.glob(f"{root}/{c['dir']}/src/**/*.rs", recursive=True) + glob.glob(f"{root}/{c['dir']}/build.rs")
    src[n] = "\n".join(open(f, errors='ignore').read() for f in fs)
edges = {}
for n, c in C.items():
    for kind in ('normal_int', 'dev_int', 'build_int'):
        for p, v in c[kind].items():
            cand = {v['alias'].replace('-', '_'), C[p]['lib_name']}
            cnt = 0; items = collections.Counter()
            for a in cand:
                for m in re.finditer(r'\b' + re.escape(a) + r'::((?:\{[^}]*\})|[A-Za-z_][A-Za-z0-9_]*)', src[n]):
                    cnt += 1; items[m.group(1)[:40]] += 1
            edges[f"{n}->{p}:{kind[:-4]}"] = dict(count=cnt, top=items.most_common(6), optional=v['optional'])
json.dump(edges, open(out, 'w'), indent=1)
zero = [(k, v) for k, v in edges.items() if v['count'] == 0 and ':normal' in k]
print("normal edges:", sum(1 for k in edges if ':normal' in k), "zero-ref normal:", len(zero))
for k, v in sorted(zero): print(" ", k, 'optional' if v['optional'] else '')
thin = [(k, v) for k, v in edges.items() if 0 < v['count'] <= 3 and ':normal' in k]
print("thin (<=3 refs):", len(thin))
for k, v in sorted(thin): print(" ", k, v['count'], v['top'])
print("all edges (refs, top items):")
for k, v in sorted(edges.items()): print(f"  {k:55} {v['count']:5}  {v['top']}")
