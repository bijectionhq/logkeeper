"""Crate-boundary policies, checked the way Bijection's build checks them (tools/stack/build/cargo/units.py:
`read_boundary_policy`, `validate_direct_boundaries` and `validate_declared_closures`), on `cargo metadata`
alone. Compiles nothing.

A policy is {"format": 1, "zones": {zone: [package]}, "production_source_deny": [dir], "boundaries": [rule]}.
A rule has `id`, `from`, `to` (package names or `@zone`), `context` (library | consumer | product) and
`graphs` (declared and/or resolved), and at most one of:
- `direct_allow: "to"`: `from` packages may name only `to` packages among workspace members (dev edges:
  only `dev_allow`); `direct_allow: "from"`: only `from` packages may name `to` packages;
- `direct_deny: [section]`: these manifest sections of `from` packages may not name a `to` package.
A rule with neither is a closure rule: no `from` package may reach a `to` package through declared normal
and build edges between first-party packages. The build also checks `resolved` rules on the resolved unit
graph; without a build that graph is unknown, so a `resolved`-only rule is checked on the declared graph,
which can only over-report.
Besides the rules: a first-party package must sit in a zone (when zones exist); a first-party package may not
take a normal or build path dependency under `production_source_deny`, and no package under a proof directory.
Names that match no package are reported as stale, and a malformed policy as `policy` findings.
"""
import os

from .workspace import SECTION

FIELDS = {'id', 'from', 'to', 'context', 'graphs'}


def _expand(selectors, zones, problems, where):
    out = []
    for s in selectors if isinstance(selectors, list) else []:
        if isinstance(s, str) and s.startswith('@'):
            if s[1:] in zones: out.extend(zones[s[1:]])
            else: problems.append(f'{where}: unknown zone {s}')
        elif isinstance(s, str): out.append(s)
        else: problems.append(f'{where}: invalid selector {s!r}')
    return out


def validate(policy):
    """The structural checks of units.py's read_boundary_policy, collected instead of raised."""
    p = []
    if not isinstance(policy, dict) or set(policy) - {'zones', 'production_source_deny'} != {'format', 'boundaries'}:
        return ['the policy needs exactly format and boundaries, plus optional zones and production_source_deny']
    zoned = set()
    for z, members in policy.get('zones', {}).items():
        if not members or len(set(members)) != len(members) or zoned & set(members):
            p.append(f'zone {z}: empty, duplicated or overlapping another zone')
        zoned |= set(members)
    seen = set()
    for b in policy['boundaries']:
        bid = b.get('id', '?') if isinstance(b, dict) else '?'
        if not isinstance(b, dict) or set(b) - {'direct_allow', 'dev_allow', 'direct_deny'} != FIELDS:
            p.append(f'{bid}: fields must be id, from, to, context, graphs plus direct_allow/dev_allow/direct_deny'); continue
        allow, deny = b.get('direct_allow'), b.get('direct_deny')
        if 'direct_deny' in b and (allow or not deny or any(k not in SECTION.values() for k in deny)):
            p.append(f'{bid}: invalid direct_deny')
        if ('direct_allow' in b and allow not in ('from', 'to')) or ('dev_allow' in b and not allow) or \
                ((allow or deny) and (b['context'] != 'product' or b['graphs'] != ['declared'])):
            p.append(f'{bid}: a direct rule must be product context with graphs ["declared"]')
        if bid in seen or b['context'] not in ('library', 'consumer', 'product') or not b['graphs'] or \
                any(x not in ('declared', 'resolved') for x in b['graphs']):
            p.append(f'{bid}: duplicate id, or invalid context or graphs')
        seen.add(bid)
    return p


def check(ws, policy, first_party_dirs, proof_dirs):
    """Findings of one policy: a list of {rule, kind, message}."""
    found = [{'rule': 'policy', 'kind': 'policy', 'message': m} for m in validate(policy)]
    if found and not isinstance(policy, dict): return found
    zones = policy.get('zones', {})
    names, everything = set(ws.packages), {p['name'] for p in ws.meta['packages']}
    first_party = {n for n in ws.packages if any(ws.dir[n] == d or ws.dir[n].startswith(d + '/') for d in first_party_dirs)} \
        if first_party_dirs is not None else set(ws.packages)
    in_proofs = {n for n in ws.packages if any(ws.dir[n] == d or ws.dir[n].startswith(d + '/') for d in proof_dirs)}
    add = lambda rule, kind, msg: found.append({'rule': rule, 'kind': kind, 'message': msg})
    problems = []

    zoned = {m for ms in zones.values() for m in ms}
    for z, ms in zones.items():
        for m in ms:
            if m not in everything: add(f'zone {z}', 'stale', f'{m} matches no package')
    for n in sorted(first_party - in_proofs):
        if zones and n not in zoned: add('zones', 'unzoned', f'{n} ({ws.dir[n]}) has no zone')
    deny_dirs = [os.path.normpath(os.path.join(ws.root, d)) for d in policy.get('production_source_deny', [])]
    proof_abs = [os.path.normpath(os.path.join(ws.root, d)) for d in proof_dirs]
    for n in sorted(names - in_proofs):
        base = os.path.join(ws.root, ws.dir[n])
        denied = proof_abs + (deny_dirs if n in first_party else [])
        for d in ws.packages[n]['dependencies']:
            if d['kind'] in (None, 'build') and d.get('path'):
                target = os.path.normpath(os.path.join(base, d['path']) if not os.path.isabs(d['path']) else d['path'])
                if any(target == x or target.startswith(x + os.sep) for x in denied):
                    add('production_source_deny', 'source',
                        f"{n} -> {d['name']} (path {os.path.relpath(target, ws.root)}, {d['kind'] or 'normal'})")

    # declared normal and build edges between first-party packages, for closure rules
    adj = {n: sorted({d['name'] for d in ws.packages[n]['dependencies'] if d['kind'] in (None, 'build')})
           for n in first_party}
    for b in policy.get('boundaries', []):
        if not isinstance(b, dict) or 'id' not in b: continue
        src = _expand(b.get('from'), zones, problems, b['id'])
        dst = _expand(b.get('to'), zones, problems, b['id'])
        dev = _expand(b.get('dev_allow', []), zones, problems, b['id'])
        for x in sorted(set(src + dst + dev) - everything): add(b['id'], 'stale', f'{x} matches no package')
        allow, deny = b.get('direct_allow'), b.get('direct_deny', ())
        if allow or deny:
            S, T = set(src), set(dst)
            permitted = {None: S if allow == 'from' else T, 'dev': set(dev)}
            for n in sorted(names - in_proofs):
                if allow != 'from' and n not in S: continue
                for d in ws.packages[n]['dependencies']:
                    t, k = d['name'], d['kind']
                    if t not in names: continue
                    if allow == 'from': bad = t in T and n not in permitted.get(k, ())
                    elif allow == 'to': bad = t not in permitted.get(k, ())
                    else: bad = t in T and SECTION[k or 'normal'] in deny
                    if bad: add(b['id'], 'direct', f"{n} -> {t} ({k or 'normal'})")
            continue
        graphs = b.get('graphs', [])
        if 'declared' not in graphs and 'resolved' not in graphs: continue
        how = 'declared' if 'declared' in graphs else 'resolved, checked on the declared graph'
        forbidden = set(dst)
        for owner in src:
            if owner not in first_party: continue
            reached, pending = {owner}, [(owner,)]
            while pending:
                path = pending.pop()
                for t in adj.get(path[-1], ()):
                    if t in reached: continue
                    reached.add(t)
                    if t in forbidden: add(b['id'], 'closure', ' -> '.join(path + (t,)) + f' ({how})')
                    if t in adj: pending.append(path + (t,))
    found += [{'rule': 'policy', 'kind': 'policy', 'message': m} for m in problems]
    return found


def boundaries(ws, cfg, done, load):
    """Every configured policy; `load(spec)` reads a policy from the config or the analysed tree."""
    first_party = done['_config']['workspace'].get('first_party')
    proof_dirs = done['_config']['workspace'].get('proof_dirs', [])
    out, text, violations = {}, [], []
    for p in cfg:
        policy = load(p['policy'])
        found = check(ws, policy, first_party, proof_dirs)
        enforce = p.get('enforce', True)
        n_rules = len(policy.get('boundaries', [])) if isinstance(policy, dict) else 0
        out[p['name']] = {'rules': n_rules, 'findings': found, 'enforce': enforce}
        by_kind = {k: [f for f in found if f['kind'] == k] for k in ('policy', 'stale', 'unzoned', 'source', 'direct', 'closure')}
        text.append(f"=== {p['name']} ({p['policy'] if isinstance(p['policy'], str) else 'inline'}): {n_rules} rules, "
                    f"{len(found)} findings{'' if enforce else ' (report only)'}")
        for k, title in (('direct', 'direct manifest edges'), ('closure', 'declared closures'),
                         ('unzoned', 'first-party packages without a zone'), ('source', 'production source paths'),
                         ('stale', 'names matching no package'), ('policy', 'malformed policy')):
            text.append(f'== {title}: {len(by_kind[k])}')
            text += [f"  {f['rule']}: {f['message']}" for f in by_kind[k]]
        violations += [{'rule': f"{p['name']}/{f['rule']}", 'message': f['message'], 'enforce': enforce}
                       for f in found if f['kind'] != 'stale']
    summary = {name: len(v['findings']) for name, v in out.items()}
    return {'summary': summary, 'details': out, 'violations': violations, 'text': text}
