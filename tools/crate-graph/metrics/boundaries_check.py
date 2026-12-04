"""Check a crate-boundary policy against `cargo metadata` JSON. Compiles nothing.

usage: python3 -I boundaries_check.py meta.json boundaries.json

Policy: {"zones": {"z": [pkg, ...]}, "boundaries": [rule, ...]}. A rule names `from` and `to` package lists
(`@zone` expands a zone) and either
- `direct_allow: "to"`: `from` packages may depend directly on workspace packages in `to` only
  (dev edges on `dev_allow` only);
- `direct_allow: "from"`: only `from` packages may depend directly on `to` packages;
- `direct_deny: ["dependencies", ...]`: those manifest sections may not name a `to` package;
and/or `graphs: ["declared"]` (or "resolved"): no `from` package may reach a `to` package through normal
dependencies at all. Names that match no package are reported as stale.
"""
import json, sys
from collections import defaultdict

meta = json.load(open(sys.argv[1]))
policy = json.load(open(sys.argv[2]))
zones = policy.get('zones', {})
ws_ids = set(meta['workspace_members'])
pk = {p['id']: p for p in meta['packages']}
ws = [pk[i] for i in ws_ids]
ws_names = {p['name'] for p in ws}
all_names = {p['name'] for p in meta['packages']}
by_name = {p['name']: p for p in ws}

def sel(xs):
    out = []
    for s in xs:
        out.extend(zones[s[1:]] if s.startswith('@') else [s])
    return out

# normal (non-dev, non-build) workspace edges, all targets/optional included (declared view)
norm = defaultdict(set)
for p in ws:
    for d in p['dependencies']:
        if d['name'] in ws_names and d['kind'] is None:
            norm[p['name']].add(d['name'])

def reach(src):
    seen, stack, parent = set(), [src], {}
    while stack:
        c = stack.pop()
        for n in norm[c]:
            if n not in seen:
                seen.add(n); parent[n] = c; stack.append(n)
    return seen, parent

def chain(parent, src, dst):
    out = [dst]
    while out[-1] != src:
        out.append(parent[out[-1]])
    return ' -> '.join(reversed(out))

direct, trans, stale = [], [], set()
for z, members in zones.items():
    for m in members:
        if m not in ws_names:
            stale.add(f'zone {z}: {m}')
for b in policy['boundaries']:
    src, dst = sel(b['from']), sel(b['to'])
    for n in src + dst + sel(b.get('dev_allow', [])):
        if n not in all_names:
            stale.add(f"{b['id']}: {n}")
    allow, deny = b.get('direct_allow'), b.get('direct_deny', ())
    if allow or deny:
        S, T = set(src), set(dst)
        perm = {None: S if allow == 'from' else T, 'dev': set(sel(b.get('dev_allow', [])))}
        for p in ws:
            if allow != 'from' and p['name'] not in S:
                continue
            for d in p['dependencies']:
                t, k = d['name'], d['kind']
                if t not in ws_names:
                    continue
                kn = {None: 'dependencies', 'build': 'build-dependencies', 'dev': 'dev-dependencies'}[k]
                if allow == 'from':
                    bad = t in T and p['name'] not in perm.get(k, ())
                elif allow == 'to':
                    bad = t not in perm.get(k, ())
                else:
                    bad = t in T and kn in deny
                if bad:
                    direct.append(f"{b['id']}: {p['name']} -> {t} ({k or 'normal'})")
    if 'resolved' in b.get('graphs', []) or ('declared' in b.get('graphs', []) and not (allow or deny)):
        for s in src:
            if s not in ws_names:
                continue
            seen, parent = reach(s)
            for t in dst:
                if t in seen:
                    trans.append(f"{b['id']} [{','.join(b['graphs'])}]: {chain(parent, s, t)}")

print(f"{len(policy['boundaries'])} rules, {len(ws)} workspace packages")
print(f"== direct-manifest violations: {len(set(direct))}"); [print('  ' + x) for x in sorted(set(direct))]
print(f"== transitive (normal deps, all features) violations: {len(set(trans))}"); [print('  ' + x) for x in sorted(set(trans))]
print(f"== names matching no package: {len(stale)}"); [print('  ' + x) for x in sorted(stale)]
