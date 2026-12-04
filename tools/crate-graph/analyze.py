#!/usr/bin/env python3
"""Depth, fan-out, fan-in and transitive closure of every workspace crate, over normal dependencies.

usage: python3 -I analyze.py [crates.json]
"""
import collections, functools, json, sys
sys.setrecursionlimit(10000)
C = json.load(open(sys.argv[1] if len(sys.argv) > 1 else 'crates.json'))
N = sorted(C)
G = {n: set(C[n]['normal_int']) - {n} for n in N}
@functools.lru_cache(None)
def depth(n): return 0 if not G[n] else 1 + max(depth(m) for m in G[n])
@functools.lru_cache(None)
def closure(n):
    s = set()
    for m in G[n]: s |= {m} | closure(m)
    return frozenset(s)
rev = collections.defaultdict(set)
for n in N:
    for m in G[n]: rev[m].add(n)
@functools.lru_cache(None)
def rclosure(n):
    s = set()
    for m in rev[n]: s |= {m} | rclosure(m)
    return frozenset(s)
print("name depth fanout fanin transitive_deps transitive_dependents loc dir")
for n in sorted(N, key=lambda n: (depth(n), n)):
    print(f"{n:34} d={depth(n):2} out={len(G[n]):3} in={len(rev[n]):3} T={len(closure(n)):3} R={len(rclosure(n)):3} loc={C[n]['loc']:7} {C[n]['dir']}")
