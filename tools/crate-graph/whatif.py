#!/usr/bin/env python3
"""Simulate deleting every zero-reference normal edge and demoting every test-only one; report depth and
closure per crate before and after.

usage: python3 -I whatif.py [crates.json] [edges.json] [prod_test_refs.json] [--keep a->b ...]

--keep a->b keeps an edge the reference count misses (macro-emitted paths, generated code).
"""
import functools, json, sys
sys.setrecursionlimit(10000)
args = [a for a in sys.argv[1:]]
keep = {tuple(args[i + 1].split('->')) for i, a in enumerate(args) if a == '--keep'}
pos = [a for i, a in enumerate(args) if a != '--keep' and (i == 0 or args[i - 1] != '--keep')]
C = json.load(open(pos[0] if len(pos) > 0 else 'crates.json'))
E = json.load(open(pos[1] if len(pos) > 1 else 'edges.json'))
PT = json.load(open(pos[2] if len(pos) > 2 else 'prod_test_refs.json'))
G0 = {n: set(C[n]['normal_int']) - {n} for n in C}
G = {n: set(s) for n, s in G0.items()}
removed = []
for n in C:
    for m in list(G[n]):
        if (n, m) in keep: continue
        e = E[f"{n}->{m}:normal"]; p, t = PT[f"{n}->{m}"]
        if e['count'] == 0 or (p == 0 and t > 0):
            G[n].discard(m); removed.append((n, m, 'zero-ref' if e['count'] == 0 else 'test-only'))
print("removed", len(removed), removed)
def mk(G):
    @functools.lru_cache(None)
    def d(n): return 0 if not G[n] else 1 + max(d(m) for m in G[n])
    @functools.lru_cache(None)
    def cl(n):
        s = set()
        for m in G[n]: s |= {m} | cl(m)
        return frozenset(s)
    return d, cl
d0, c0 = mk(G0); d1, c1 = mk(G)
for n in sorted(C, key=lambda n: -d0(n)):
    print(f"{n:28} depth {d0(n):2}->{d1(n):2}  closure {len(c0(n)):3}->{len(c1(n)):3}")
