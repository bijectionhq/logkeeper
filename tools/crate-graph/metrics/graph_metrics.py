#!/usr/bin/env python3
"""Workspace crate-graph metrics at git revisions, read from Cargo.toml blobs (no checkout, no cargo).

usage: python3 -I graph_metrics.py --repo <git-dir> [--boundaries path/in/repo.json] <rev>...

Members come from the root manifest's `[workspace] members` at each revision (globs expanded against the
tree, `exclude` honoured), plus the root package itself when the root manifest has a `[package]`.
Edges are normal dependencies (target-specific and optional included) on other members.
"""
import fnmatch, json, os, re, statistics, subprocess, sys, tomllib
from functools import lru_cache

def arg(name, default=None):
    a = sys.argv
    return a[a.index(name) + 1] if name in a else default
REPO = arg('--repo')
BOUNDARIES = arg('--boundaries')
def git(*a): return subprocess.run(['git', '-C', REPO, *a], capture_output=True, check=True).stdout

def packages(rev):
    """{name: (dir, manifest)} for the workspace members at rev."""
    tree = git('ls-tree', '-r', '--name-only', rev).decode().split('\n')
    manifests = {f.rsplit('/', 1)[0] if '/' in f else '.' for f in tree if f == 'Cargo.toml' or f.endswith('/Cargo.toml')}
    root = tomllib.loads(git('show', f'{rev}:Cargo.toml').decode())
    ws = root.get('workspace', {})
    dirs = set()
    for pat in ws.get('members', []):
        pat = os.path.normpath(pat)
        dirs |= {d for d in manifests if fnmatch.fnmatchcase(d, pat)}
    dirs -= {d for d in dirs for ex in ws.get('exclude', []) if fnmatch.fnmatchcase(d, os.path.normpath(ex))}
    if 'package' in root: dirs.add('.')
    pk = {}
    for d in sorted(dirs):
        t = root if d == '.' else tomllib.loads(git('show', f'{rev}:{d}/Cargo.toml').decode())
        if 'package' in t: pk[t['package']['name']] = (d, t)
    return pk

def src_bytes(rev, d):
    """Bytes of .rs under d/src at rev."""
    out = git('ls-tree', '-r', '-l', rev, '--', ('' if d == '.' else d + '/') + 'src').decode()
    return sum(int(l.split()[3]) for l in out.splitlines() if l.endswith('.rs') and l.split()[3].isdigit())

def graph(pk):
    names = set(pk)
    def deps(t):
        out = set()
        secs = [t.get('dependencies', {})] + [tgt.get('dependencies', {}) for tgt in t.get('target', {}).values()]
        for sec in secs:
            for k, v in sec.items():
                n = v.get('package', k) if isinstance(v, dict) else k
                if n in names: out.add(n)
        return out
    return {n: deps(t) - {n} for n, (d, t) in pk.items()}

def metrics(rev):
    pk = packages(rev)
    g = graph(pk)
    memo = {}; visiting = set(); cycles = [0]
    def depth(n):
        if n in memo: return memo[n]
        if n in visiting: cycles[0] += 1; return 0
        visiting.add(n)
        v = 1 + max([depth(m) for m in g[n]], default=-1)
        visiting.discard(n); memo[n] = v; return v
    @lru_cache(None)
    def clos(n):
        seen = set(); st = list(g[n])
        while st:
            m = st.pop()
            if m in seen: continue
            seen.add(m); st.extend(g[m])
        return frozenset(seen)
    def chain(n):
        c = [n]
        while g[c[-1]]:
            c.append(max(sorted(g[c[-1]]), key=depth))
        return c
    top = max(sorted(g), key=depth)
    rev_g = {n: set() for n in g}
    for n, ds in g.items():
        for m in ds: rev_g[m].add(n)
    cl = [len(clos(n)) for n in g]
    rules = None
    if BOUNDARIES:
        try:
            b = json.loads(git('show', f'{rev}:{BOUNDARIES}'))
            rules = len(b.get('boundaries', b) if isinstance(b, dict) else b)
        except Exception: pass
    return dict(rev=rev, packages=len(g), edges=sum(map(len, g.values())),
                mean_direct=round(statistics.mean(map(len, g.values())), 2),
                mean_closure=round(statistics.mean(cl), 2), median_closure=statistics.median(cl),
                total_closure=sum(cl), max_depth=depth(top), top=top, spine=chain(top),
                fan_in={n: len(rev_g[n]) for n in sorted(g)},
                src_kb={n: src_bytes(rev, pk[n][0]) // 1000 for n in sorted(g)},
                probes={n: (depth(n), len(clos(n))) for n in sorted(g)},
                boundary_rules=rules, cycle_hits=cycles[0])

if __name__ == '__main__':
    revs = [a for i, a in enumerate(sys.argv[1:], 1) if not a.startswith('--') and sys.argv[i - 1] not in ('--repo', '--boundaries')]
    print(json.dumps([metrics(r) for r in revs], indent=1, default=list))
