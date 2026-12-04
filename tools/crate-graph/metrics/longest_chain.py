#!/usr/bin/env python3
"""Longest dependency chain over normal (non-dev, non-build) workspace dependencies. Compiles nothing.

usage: python3 -I longest_chain.py <metadata.json> [--top N] [--through crate]

Reads `cargo metadata --format-version 1` JSON, with or without `--no-deps`. Nodes are first-party workspace members: vendored
third-party crates (under a `vendor/` directory) are external, like registry crates. Edges
are resolved dependencies of kind normal (target-specific and optional included); dev and build
edges are left out. The length counts crates on the chain (the study's "links"; edges = length - 1).
Prints the longest length and one longest chain; --top N lists the N crates with the deepest chains.
"""
import json, sys
from functools import lru_cache

fold = lambda n: n.replace('-', '_')
args = sys.argv[1:]
meta = json.load(open(args[0]))
top = int(args[args.index('--top') + 1]) if '--top' in args else 0
pkgs = {p['id']: p for p in meta['packages']}
members = {i for i in meta['workspace_members'] if '/vendor/' not in pkgs[i]['manifest_path']}
names = {fold(pkgs[i]['name']) for i in members}
graph = {}
if meta.get('resolve'):
    for node in meta['resolve']['nodes']:
        if node['id'] not in members:
            continue
        n = fold(pkgs[node['id']]['name'])
        graph[n] = sorted({fold(pkgs[d['pkg']]['name']) for d in node['deps']
                           if d['pkg'] in members and any(k['kind'] is None for k in d['dep_kinds'])})
else:  # `cargo metadata --no-deps`: no resolve graph; read the declared dependencies instead
    for i in members:
        n = fold(pkgs[i]['name'])
        graph[n] = sorted({fold(d['name']) for d in pkgs[i]['dependencies']
                           if d['kind'] is None and fold(d['name']) in names} - {n})
sys.setrecursionlimit(10000)

@lru_cache(None)
def depth(n):
    best = (1, (n,))
    for d in graph.get(n, ()):
        l, chain = depth(d)
        if l + 1 > best[0]:
            best = (l + 1, (n,) + chain)
    return best

roots = sorted(graph, key=lambda n: -depth(n)[0])
l, chain = depth(roots[0])
print(f'longest chain: {l} crates ({l - 1} edges)')
print(' -> '.join(chain))
for n in roots[:top]:
    print(f'{depth(n)[0]:3d} {n}')
