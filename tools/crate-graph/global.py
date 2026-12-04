#!/usr/bin/env python3
"""Critical path, depth-driving thin edges, dev-dependency cycles and transitive redundancy.

usage: python3 -I global.py [crates.json] [edges.json]

The critical path starts at the deepest crate and follows its deepest dependency. A depth-driving edge is
one whose removal lowers its source's depth; the thin ones (<= 3 references) are listed.
"""
import functools, json, sys
sys.setrecursionlimit(10000)
C = json.load(open(sys.argv[1] if len(sys.argv) > 1 else 'crates.json'))
E = json.load(open(sys.argv[2] if len(sys.argv) > 2 else 'edges.json'))
N = sorted(C)
G = {n: set(C[n]['normal_int']) - {n} for n in N}
@functools.lru_cache(None)
def depth(n): return 0 if not G[n] else 1 + max(depth(m) for m in G[n])
def path(n):
    p = [n]
    while G[n]:
        n = max(sorted(G[n]), key=depth); p.append(n)
    return p
top = max(N, key=lambda n: (depth(n), n))
print("CRITICAL PATH:", " -> ".join(path(top)))
for start in N:
    if start != top: print(f"path {start}:", " -> ".join(path(start)))
print("\nDEPTH-DRIVING edges with <=3 refs (the source would drop depth if cut):")
for n in N:
    if not G[n]: continue
    d = depth(n)
    for m in G[n]:
        if depth(m) == d - 1:
            rest = [depth(x) for x in G[n] if x != m]
            nd = 1 + max(rest) if rest else 0
            refs = E.get(f"{n}->{m}:normal", {}).get('count')
            if nd < d and refs is not None and refs <= 3:
                print(f"  {n}(d{d}) -> {m}  refs={refs}  cutting gives d{nd}")
D = {n: set(C[n]['dev_int']) | G[n] for n in N}
idx = {}; low = {}; st = []; on = set(); sccs = []; i = [0]
def sc(v):
    idx[v] = low[v] = i[0]; i[0] += 1; st.append(v); on.add(v)
    for w in D[v]:
        if w == v: continue
        if w not in idx: sc(w); low[v] = min(low[v], low[w])
        elif w in on: low[v] = min(low[v], idx[w])
    if low[v] == idx[v]:
        s = []
        while True:
            w = st.pop(); on.discard(w); s.append(w)
            if w == v: break
        if len(s) > 1: sccs.append(s)
for v in N:
    if v not in idx: sc(v)
print("\nDEV-DEP CYCLES (SCCs incl dev edges):", [sorted(s) for s in sccs])
@functools.lru_cache(None)
def clo(n):
    s = set()
    for m in G[n]: s |= {m} | clo(m)
    return frozenset(s)
red = [(n, m) for n in N for m in G[n] if any(m in clo(x) for x in G[n] if x != m)]
print("\nedges total", sum(len(G[n]) for n in N), "transitively redundant direct edges", len(red), red)
