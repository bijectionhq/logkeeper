#!/usr/bin/env python3
"""Rust source bytes reachable through normal workspace dependencies, per crate, at git revisions.

usage: python3 -I code_closure.py --repo <git-dir> <rev>...

A crate's closure is the crate itself plus every member it reaches through normal dependencies; the
number is the .rs bytes under those crates' src/ trees. Read code reach, not crate count.
"""
import importlib.util, json, os, statistics, sys
here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location('gm', os.path.join(here, 'graph_metrics.py'))
gm = importlib.util.module_from_spec(spec); spec.loader.exec_module(gm)

def clos(g, n):
    s = set(); st = list(g[n])
    while st:
        m = st.pop()
        if m not in s: s.add(m); st.extend(g[m])
    return s

out = {}
revs = [a for i, a in enumerate(sys.argv[1:], 1) if not a.startswith('--') and sys.argv[i - 1] not in ('--repo', '--boundaries')]
for rev in revs:
    pk = gm.packages(rev); g = gm.graph(pk)
    size = {n: gm.src_bytes(rev, d) for n, (d, t) in pk.items()}
    reach = {n: size[n] + sum(size[m] for m in clos(g, n)) for n in g}
    out[rev] = {'per_crate_KB': {n: {'own': size[n] // 1000, 'closure': reach[n] // 1000,
                                     'deps': sorted(clos(g, n))} for n in sorted(g)},
                'mean_closure_KB': round(statistics.mean(reach.values()) / 1e3, 1),
                'total_closure_KB': sum(reach.values()) // 1000,
                'workspace_KB': sum(size.values()) // 1000}
print(json.dumps(out, indent=1))
