#!/usr/bin/env python3
"""The endgame scorecard: how far the workspace is from its target crate graph. Compiles nothing.

Config (`endgame`): `targets` [{crate, job, zone?}], `waves` [{n, name, status}], `map` (module, bin or crate
-> target crate), `items` (type -> target crate), `production` (crates `unnamed_pub` counts) and `rules`.
`modgraph_run` names the liveness run whose module graph the rules read (default: the first run).

Every rule ends `pass`, `fail` or `pending`, with its evidence. A rule is pending while a crate it
`requires` is not a workspace member, or while its `wave` is not done (`status: "done"` in the waves list,
or `--wave N` for waves 1..N). A pending rule is still measured, and the measurement is printed after
"now:", but it never gates. A rule with `"enforce": false` is reported and never gates.

Rule kinds (closures follow normal and build dependencies between workspace members, optional ones
included; dev-dependencies are not in a closure):
- closure_excludes {from, exclude}: no `from` crate's closure holds an `exclude` crate;
- closure_equals {crate, equals}: the crate's closure is exactly `equals`;
- no_deps {crate, forbid_any_kind, source_forbid}: no normal or build dependency at all, no dependency of any
  kind named in `forbid_any_kind`, and no `source_forbid` regex in the crate's non-test source;
- dev_only {crate}: no workspace member depends on the crate except as a dev-dependency;
- defined_only_in {owner, items}: every item is defined (struct, enum, union, trait, type) in the owner
  crate and in no other workspace crate;
- modrules {ids}: these rules of rules/modules.json have no violating edge in the modgraph run;
- no_module_named {segments}: no library module path holds one of these segments;
- facade {namespaces?}: every pub item something outside its crate names is exported at the crate root, or by a
  pub module directly under the root that `namespaces` declares (`{lib: {module: why}}`, lib and module as the
  module graph names them, e.g. `{"my_crate": {"my_crate::wire": "..."}}`);
- max_depth {max, over?}: the longest dependency chain between members has at most `max` edges; with
  `over: "production"` only the `production` crates and the edges between them count (a dev-only crate
  such as the test kit, which depends on everything, is left out);
- module_cycles {max}: module cycles over all production use edges;
- unnamed_pub {max, api?}: pub items (re-exports included) nothing outside their crate names, over production
  crates, less those `api` declares (`{crate: [{items, why}]}`: named by a consumer outside the workspace, or
  deliberate API);
- boundaries {policy}: the named boundary policy (config `boundaries`) has no finding other than stale names;
- members_within {allow}: every first-party member is a target crate or listed in `allow`.
Any rule may also carry `modrules: [id]`, checked as in `modrules`.

Progress is the share of production library lines (test modules left out) and bin lines that already sit
in their target crate. A module's target is the longest `map` entry naming it or an ancestor, else a `crate`
entry for its crate; an unmapped module stays in its own crate when that crate is a target crate.
"""
import os, re

TYPE_KINDS = {'struct', 'enum', 'union', 'trait', 'type'}


class World:
    def __init__(self, meta, mg, first_party=None):
        pk = {p['id']: p for p in meta['packages']}
        self.members = {pk[i]['name']: pk[i] for i in meta['workspace_members']}
        self.lib = {}       # lib crate name (as in module ids) -> package name
        for n, p in self.members.items():
            for t in p['targets']:
                if set(t['kind']) & {'lib', 'rlib', 'proc-macro'}:
                    self.lib[t['name'].replace('-', '_')] = n
        self.edges = {n: set() for n in self.members}
        self.dev = {n: set() for n in self.members}
        for n, p in self.members.items():
            for d in p['dependencies']:
                if d['name'] in self.members and d['name'] != n:
                    (self.dev if d['kind'] == 'dev' else self.edges)[n].add(d['name'])
        self.first_party = set(first_party if first_party is not None else self.members)
        self.boundaries = {}
        self.mg = mg
        self.mods = [m for m in mg.get('modules', []) if not m.get('test')]

    def closure(self, src):
        seen, stack = set(), [src]
        while stack:
            for t in self.edges.get(stack.pop(), ()):
                if t not in seen: seen.add(t); stack.append(t)
        return seen

    def depth(self, nodes=None):
        """(edges, chain) of the longest normal-dependency chain, over `nodes` (default: every member)."""
        nodes = set(self.members) if nodes is None else set(nodes) & set(self.members)
        memo = {}
        def d(n, path=()):
            if n in path: return (0, (n,))
            if n not in memo:
                memo[n] = max(((1 + e, (n,) + c) for e, c in (d(t, path + (n,)) for t in self.edges[n] if t in nodes)),
                              default=(0, (n,)))
            return memo[n]
        return max((d(n) for n in sorted(nodes)), default=(0, ()))

    def pkg_of(self, mod_id):
        return self.lib.get(mod_id.split('::')[0])

    def modrule(self, rid):
        for r in self.mg.get('rules', []):
            if r['id'] == rid: return len(r['violations'])
        return None


def source_hits(pkg, patterns):
    lib = next((t for t in pkg['targets'] if set(t['kind']) & {'lib', 'rlib'}), None)
    if not lib: return []
    root, hits = os.path.dirname(lib['src_path']), []
    for dp, _, fs in os.walk(root):
        for f in sorted(fs):
            if not f.endswith('.rs') or f == 'tests.rs' or f.endswith('_tests.rs'): continue
            path = os.path.join(dp, f)
            text = open(path, errors='ignore').read()
            text = text.split('#[cfg(test)]')[0]
            text = re.sub(r'/\*.*?\*/', '', text, flags=re.S)
            for i, line in enumerate(text.splitlines(), 1):
                code = line.split('//')[0]
                for p in patterns:
                    if re.search(p, code): hits.append(f'{os.path.relpath(path, root)}:{i} {p}')
    return hits


def evaluate(r, w):
    """(ok, evidence) for one rule, measured on the workspace as it is."""
    k, bad = r['kind'], []
    if k == 'closure_excludes':
        for s in r['from']:
            if s in w.members:
                hit = sorted(w.closure(s) & set(r['exclude']))
                if hit: bad.append(f"{s} reaches {', '.join(hit)}")
        ok = not bad
        have = [s for s in r['from'] if s in w.members]
        ev = '; '.join(bad) or ('closures: ' + '; '.join(
            f"{s} = {{{', '.join(sorted(w.closure(s)))}}}" for s in have) if have else 'no crate of ' + ', '.join(r['from']) + ' yet')
    elif k == 'closure_equals':
        c = r['crate']; got = w.closure(c) if c in w.members else set()
        ok = c in w.members and got == set(r['equals'])
        ev = f"{c} closure = {{{', '.join(sorted(got))}}}, want {{{', '.join(sorted(r['equals']))}}}"
    elif k == 'no_deps':
        c = r['crate']; p = w.members.get(c)
        if not p: return False, f'{c} is not a member'
        deps = [f"{d['name']} ({d['kind'] or 'normal'})" for d in p['dependencies'] if d['kind'] in (None, 'build')]
        forb = [f"{d['name']} ({d['kind'] or 'normal'})" for d in p['dependencies'] if d['name'] in r.get('forbid_any_kind', ())]
        src = source_hits(p, r.get('source_forbid', []))
        ok = not deps and not forb and not src
        ev = f"dependencies: {', '.join(deps) or 'none'}; forbidden: {', '.join(forb) or 'none'}; " \
             f"source hits: {len(src)}" + (f" ({', '.join(src[:4])})" if src else '')
    elif k == 'dev_only':
        c = r['crate']
        bad = sorted(n for n in w.members if c in w.edges[n])
        users = sorted(n for n in w.members if c in w.dev[n])
        ok = not bad
        ev = (f"normal or build dependency from: {', '.join(bad)}" if bad else
              f"dev-dependency of: {', '.join(users) or 'nobody'}")
    elif k == 'defined_only_in':
        owner = r['owner']; defs = {}
        for m in w.mods:
            for n, (kind, _vis) in m.get('defs', {}).items():
                if n in r['items'] and kind in TYPE_KINDS:
                    defs.setdefault(n, []).append(m['id'])
        outside = [f'{n} in {x}' for n in r['items'] for x in defs.get(n, []) if w.pkg_of(x) != owner]
        absent = [n for n in r['items'] if not any(w.pkg_of(x) == owner for x in defs.get(n, []))]
        if outside: bad.append('defined outside ' + owner + ': ' + ', '.join(outside))
        if absent: bad.append('not defined in ' + owner + ': ' + ', '.join(absent))
        ok = not bad
        ev = '; '.join(bad) or f"{len(r['items'])} items, all defined in {owner} only"
    elif k == 'modrules':
        ok, ev = True, ''
    elif k == 'no_module_named':
        segs = set(r['segments'])
        hits = [m['id'] for m in w.mods if segs & set(m['id'].split('::')[1:])]
        heads = sorted({'::'.join(x.split('::')[:[i for i, s in enumerate(x.split('::')) if s in segs][0] + 1]) for x in hits})
        ok = not hits
        ev = f"{len(hits)} modules under {', '.join(heads)}" if hits else 'none'
    elif k == 'facade':
        decl = r.get('namespaces', {})
        per, via = {}, {}
        for c, s in w.mg.get('surface', {}).items():
            ns = s.get('named_outside_in_namespace', {})
            per[c] = len([x for x in s.get('named_outside_not_at_root', []) if ns.get(x) not in decl.get(c, {})])
            for x, m in ns.items():
                if m in decl.get(c, {}): via[m] = via.get(m, 0) + 1
        ok = not any(per.values())
        ev = 'items named outside but not at the root: ' + ', '.join(f'{c} {n}' for c, n in sorted(per.items()))
        if via: ev += '; through declared namespaces: ' + ', '.join(f'{m} {n}' for m, n in sorted(via.items()))
    elif k == 'max_depth':
        over = r.get('over')
        d, chain = w.depth(w.production if over == 'production' else None); ok = d <= r['max']
        ev = f"depth {d}, max {r['max']}" + (f" over the {over} crates" if over else '') + (': ' + ' -> '.join(chain) if d else '')
    elif k == 'module_cycles':
        cs = w.mg.get('cycles', {}).get('all production use edges', [])
        ok = len(cs) <= r['max']
        ev = f"{len(cs)} cycles" + (': ' + '; '.join(' -> '.join(c) for c in cs[:4]) if cs else '')
    elif k == 'unnamed_pub':
        prod = set(r.get('crates') or w.production)
        api = {c: {i for e in es for i in e['items']} for c, es in r.get('api', {}).items()}
        per, kept, left = {}, 0, []
        for c, s in w.mg.get('surface', {}).items():
            c = w.lib.get(c, c)
            if c not in prod: continue
            if 'pub_items_never_named_outside' in s:
                un = [x for x in s['pub_items_never_named_outside'] if x.rsplit('::', 1)[1] not in api.get(c, set())]
                kept += len(s['pub_items_never_named_outside']) - len(un); per[c] = len(un); left += un
            else:
                per[c] = s['pub_items'] - s['pub_items_named_outside']
        total = sum(per.values()); ok = total <= r['max']
        ev = f"{total} unnamed pub items (target {r['max']}): " + ', '.join(f'{c} {n}' for c, n in sorted(per.items()))
        if kept: ev += f"; {kept} more are declared API (the rule's `api`)"
        if left: ev += '; unnamed: ' + ', '.join(left[:12]) + (' ...' if len(left) > 12 else '')
    elif k == 'boundaries':
        found = [f for f in w.boundaries.get(r['policy'], {}).get('findings', []) if f['kind'] != 'stale']
        if r['policy'] not in w.boundaries: return False, f"no boundary policy named {r['policy']}"
        ok = not found
        ev = f"{len(found)} findings" + (': ' + '; '.join(f"{f['rule']}: {f['message']}" for f in found[:4]) if found else '')
    elif k == 'members_within':
        allowed = set(r.get('allow', [])) | {t['crate'] for t in w.targets}
        extra = sorted(w.first_party - allowed)
        ok = not extra
        ev = 'members that are not target crates: ' + (', '.join(extra) or 'none')
    else:
        return False, f'unknown rule kind {k}'
    notes = [ev] if ev else []
    for rid in r.get('modrules', r['ids'] if k == 'modrules' else []):
        n = w.modrule(rid)
        ok = ok and n == 0
        notes.append(f'module rule {rid} not in the modgraph run' if n is None else f'{rid}: {n} violating edges')
    return ok, '; '.join(notes)


def scorecard(meta, mg, cfg, wave=0, first_party=None, boundaries=None):
    """Score `cfg` (the `endgame` config) against `cargo metadata` and a modgraph run's JSON."""
    w = World(meta, mg, first_party)
    w.production = cfg.get('production', [])
    w.targets = cfg.get('targets', [])
    w.boundaries = boundaries or {}
    done = {x['n'] for x in cfg.get('waves', []) if x.get('status') == 'done' or x['n'] <= wave}
    rules = []
    for r in cfg.get('rules', []):
        missing = [c for c in r.get('requires', []) if c not in w.members]
        try:
            ok, ev = evaluate(r, w)
        except Exception as e:  # a measurement that cannot run is a failure, not a crash
            ok, ev = False, f'could not measure: {e!r}'
        why = []
        if missing: why.append('waits for ' + ', '.join(missing))
        if r.get('wave') and r['wave'] not in done: why.append(f"waits for wave {r['wave']}")
        status = 'pending' if why else ('pass' if ok else 'fail')
        rules.append({'id': r['id'], 'name': r['name'], 'status': status, 'enforce': r.get('enforce', True),
                      'reason': '; '.join(why), 'evidence': ev, 'measured': 'pass' if ok else 'fail',
                      'why': r.get('why', '')})

    targets = [{'crate': t['crate'], 'exists': t['crate'] in w.members, 'job': t.get('job', ''), 'zone': t.get('zone')}
               for t in w.targets]
    tnames = {t['crate'] for t in w.targets}
    by_crate = {e['crate']: e for e in cfg.get('map', []) if e.get('crate')}

    def target_of(mid):
        best = None
        for e in cfg.get('map', []):
            p = e.get('module')
            if p and (mid == p or mid.startswith(p + '::')) and (best is None or len(p) > len(best['module'])):
                best = e
        return best
    rows = []
    for m in w.mods:
        own = w.pkg_of(m['id']); e = target_of(m['id']) or by_crate.get(own)
        to = e['to'] if e else (own if own in tnames else None)
        rows.append({'unit': m['id'], 'lines': m['lines'], 'in': own, 'to': to,
                     'state': 'unmapped' if to is None else ('in place' if to == own else 'to move')})
    for n, p in w.members.items():
        for t in p['targets']:
            if 'bin' in t['kind']:
                e = next((x for x in cfg.get('map', []) if x.get('bin') == f"{n}:{t['name']}"), by_crate.get(n))
                to = e['to'] if e else (n if n in tnames else None)
                lines = sum(1 for _ in open(t['src_path'], errors='ignore')) if os.path.exists(t['src_path']) else 0
                rows.append({'unit': f"{n}[bin {t['name']}]", 'lines': lines, 'in': n, 'to': to,
                             'state': 'unmapped' if to is None else ('in place' if to == n else 'to move')})
    items = []
    for e in cfg.get('items', []):
        where = sorted({w.pkg_of(m['id']) for m in w.mods
                        if e['item'] in m.get('defs', {}) and m['defs'][e['item']][0] in TYPE_KINDS})
        items.append({'item': e['item'], 'in': where, 'to': e['to'],
                      'state': 'in place' if where == [e['to']] else ('missing' if not where else 'to move')})
    total = sum(r['lines'] for r in rows if r['to']); placed = sum(r['lines'] for r in rows if r['state'] == 'in place')
    pct = 100.0 * placed / total if total else 0.0
    count = {s: sum(1 for r in rules if r['status'] == s) for s in ('pass', 'fail', 'pending')}

    text = []
    pr = text.append
    pr("== ENDGAME SCORECARD")
    pr(f"progress: {pct:.1f}% of mapped lines sit in their target crate ({placed} of {total}); "
       f"target crates: {sum(t['exists'] for t in targets)}/{len(targets)} exist; "
       f"rules: {count['pass']} pass, {count['fail']} fail, {count['pending']} pending")
    pr("\n== RULES (status: pass | fail | pending; 'report' = measured, never gates)")
    for r in rules:
        tag = r['status'] + ('' if r['enforce'] else ' (report)')
        pr(f"{r['id']:4} {tag:16} {r['name']}" + (f"  -- {r['reason']}" if r['reason'] else ''))
        pr(f"{'':21}{'now: ' + r['measured'] + ', ' if r['status'] == 'pending' else ''}{r['evidence']}")
    pr("\n== TARGET CRATES")
    for t in targets:
        pr(f"{t['crate']:24} {'exists ' if t['exists'] else 'missing'}  {t['zone'] or '':14} {t['job']}")
    pr("\n== WAVES")
    for x in cfg.get('waves', []):
        pr(f"{x['n']}. {'done' if x['n'] in done else x.get('status', 'todo'):12} {x['name']}")
    pr("\n== MIGRATION MAP (production modules, test modules left out; unit -> target crate)")
    pr(f"{'unit':52} {'lines':>5}  {'now in':20} {'target':20} state")
    for r in sorted(rows, key=lambda r: (r['state'] != 'to move', r['to'] or '', r['unit'])):
        pr(f"{r['unit']:52} {r['lines']:5}  {r['in'] or '-':20} {r['to'] or '-':20} {r['state']}")
    for i in items:
        pr(f"{'item ' + i['item']:52} {'':5}  {','.join(i['in']) or '-':20} {i['to']:20} {i['state']}")
    gate = [r['id'] for r in rules if r['status'] == 'fail' and r['enforce']]
    pr(f"\nenforce: {'FAIL: ' + ', '.join(gate) if gate else 'ok (no enforced rule outside pending fails)'}")
    summary = {'progress_pct': round(pct, 1), 'lines_placed': placed, 'lines_mapped': total,
               'targets_present': sum(t['exists'] for t in targets), 'targets': len(targets), **count,
               'enforce_failures': gate}
    details = {'rules': rules, 'targets': targets, 'waves': [dict(x, done=x['n'] in done) for x in cfg.get('waves', [])],
               'map': rows, 'items': items}
    violations = [{'rule': r['id'], 'message': f"{r['name']}: {r['evidence']}", 'enforce': r['enforce']}
                  for r in rules if r['status'] == 'fail']
    return {'summary': summary, 'details': details, 'violations': violations, 'text': text}
