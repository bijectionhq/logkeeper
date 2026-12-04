"""Crate-level analyses over the first-party workspace graph (normal dependencies unless stated).

Each analysis takes the Workspace, its config section and the results so far, and returns
{"summary": {...}, "details": {...}, "violations": [...], "text": [lines]}.
"""
import collections, re, statistics

from .deadmods import block_end, strip

from .workspace import chain, closure, depths, reverse, sccs

PATH_REF = r'::((?:\{[^}]*\})|[A-Za-z_][A-Za-z0-9_]*)'
# `#[cfg(test)]` (or `cfg(any(test, ...))`, `cfg(all(test, ...))`) and the attributes after it, up to the item it gates.
CFG_TEST_ATTR = re.compile(r'#\s*\[\s*cfg\s*\(\s*(?:(?:any|all)\s*\(\s*)?test\b[^\]]*\]')


def crates(ws, cfg, done):
    """Members, size, depth, fan-in, fan-out and transitive closure (the study's graph.py and analyze.py)."""
    g = ws.graph()
    r, d = reverse(g), depths(g)
    cl = {n: closure(g, n) for n in g}
    rcl = {n: closure(r, n) for n in g}
    rows = {n: {'dir': ws.dir[n], 'loc': ws.loc(n), 'files': len(ws.files(n)), 'depth': d[n], 'fan_out': len(g[n]),
                'fan_in': len(r[n]), 'closure': len(cl[n]), 'dependents': len(rcl[n]),
                'deps': sorted(g[n]), 'dev_deps': sorted(set(ws.deps[n]['dev']) & set(g)),
                'build_deps': sorted(set(ws.deps[n]['build']) & set(g))} for n in g}
    sizes = [len(cl[n]) for n in g] or [0]
    summary = {'members': len(ws.packages), 'first_party': len(g), 'edges': sum(map(len, g.values())),
               'mean_direct': round(statistics.mean([len(v) for v in g.values()] or [0]), 2),
               'mean_closure': round(statistics.mean(sizes), 2), 'median_closure': statistics.median(sizes),
               'total_closure': sum(sizes), 'max_depth': max(d.values(), default=0),
               'loc': sum(x['loc'] for x in rows.values()), 'normal_cycles': sccs(g)}
    text = [f"{summary['first_party']} first-party crates of {summary['members']} members, {summary['edges']} normal edges, "
            f"max depth {summary['max_depth']}, mean closure {summary['mean_closure']}",
            f"{'crate':28} {'depth':>5} {'out':>4} {'in':>4} {'closure':>7} {'dependents':>10} {'loc':>8}  dir"]
    for n in sorted(g, key=lambda n: (-d[n], n)):
        x = rows[n]
        text.append(f"{n:28} {x['depth']:5} {x['fan_out']:4} {x['fan_in']:4} {x['closure']:7} {x['dependents']:10} {x['loc']:8}  {x['dir']}")
    others = sorted(set(ws.packages) - set(g))
    if others: text.append('not first-party (graph leaves out): ' + ', '.join(f'{n} ({ws.dir[n]})' for n in others))
    return {'summary': summary, 'details': {'crates': rows, 'not_first_party': others}, 'violations': [], 'text': text}


def cfg_test_spans(st):
    """Spans of the items `#[cfg(test)]` gates in stripped text: to the item's `;` or the end of its block."""
    spans = []
    for m in CFG_TEST_ATTR.finditer(st):
        i = m.end()
        while a := re.match(r'\s*#\s*\[[^\]]*\]', st[i:]):
            i += a.end()
        semi, brace = st.find(';', i), st.find('{', i)
        if brace < 0 and semi < 0: continue
        spans.append((m.start(), semi + 1 if semi >= 0 and (brace < 0 or semi < brace) else block_end(st, brace)))
    return spans


def _split_test(ws, n):
    """(production text, test text), comments and string contents removed. Test text is every file of a test,
    bench or example target, files named like tests or gated by `#[cfg(test)] mod x;`, and the items
    `#[cfg(test)]` gates inside production files; the rest of a production file stays production."""
    prod, test = [], []
    for f, role in ws.target_files(n).items():
        t = strip(ws.text(f))
        if role == 'test':
            test.append(t); continue
        last = 0
        for a, b in cfg_test_spans(t):
            if a < last: continue
            prod.append(t[last:a]); test.append(t[a:b]); last = b
        prod.append(t[last:])
    return '\n'.join(prod), '\n'.join(test)


def edges(ws, cfg, done):
    """References behind every first-party edge; zero-reference, thin and test-only normal edges
    (the study's usage.py and testonly.py)."""
    thin = cfg.get('thin_refs', 3)
    rows, split = {}, {}
    for n in ws.first_party:
        src = ws.source(n)
        for kind in ('normal', 'dev', 'build'):
            for t in sorted(set(ws.deps[n][kind]) & set(ws.first_party)):
                if t == n: continue
                items, count = collections.Counter(), 0
                for a in ws.aliases(n, t):
                    for m in re.finditer(r'\b' + re.escape(a) + PATH_REF, src):
                        count += 1; items[m.group(1)[:40]] += 1
                row = {'from': n, 'to': t, 'kind': kind, 'refs': count, 'top': items.most_common(6),
                       'optional': ws.deps[n][kind][t]['optional'], 'features': ws.deps[n][kind][t].get('features', [])}
                if kind == 'normal':
                    if n not in split: split[n] = _split_test(ws, n)
                    pats = [re.compile(r'\b' + re.escape(a) + '::') for a in ws.aliases(n, t)]
                    row['prod_refs'] = sum(len(p.findall(split[n][0])) for p in pats)
                    row['test_refs'] = sum(len(p.findall(split[n][1])) for p in pats)
                rows[f'{n}->{t}:{kind}'] = row
    normal = [r for r in rows.values() if r['kind'] == 'normal']
    # An edge no path names but that turns on features of its target is used through them: feature-only.
    feature_only = [r for r in rows.values() if r['refs'] == 0 and r['features']]
    zero = [r for r in normal if r['refs'] == 0 and not r['features']]
    zero_other = [r for r in rows.values() if r['kind'] != 'normal' and r['refs'] == 0 and not r['features']]
    thin_rows = [r for r in normal if 0 < r['refs'] <= thin]
    test_only = [r for r in normal if r['prod_refs'] == 0 and r['test_refs'] > 0]
    summary = {'edges': len(rows), 'normal': len(normal), 'zero_ref': len(zero), 'thin': len(thin_rows),
               'test_only': len(test_only), 'zero_ref_dev_build': len(zero_other), 'feature_only': len(feature_only)}
    text = [f"{len(normal)} normal edges: {len(zero)} with no reference, {len(thin_rows)} thin (<= {thin}), "
            f"{len(test_only)} used only from test code; {len(zero_other)} dev or build edges with no reference; "
            f"{len(feature_only)} edges used only to enable features"]
    for title, xs in (('ZERO-REFERENCE normal edges', zero), (f'THIN normal edges (<= {thin} refs)', thin_rows),
                      ('TEST-ONLY normal edges (heuristic)', test_only),
                      ('ZERO-REFERENCE dev and build edges', zero_other),
                      ('FEATURE-ONLY edges (no reference; enable features of their target)', feature_only)):
        text.append(f'== {title}: {len(xs)}')
        text += [f"  {r['from']} -> {r['to']}{'' if r['kind'] == 'normal' else ' (' + r['kind'] + ')'}  refs={r['refs']}"
                 + (f" prod={r['prod_refs']} test={r['test_refs']}" if r['kind'] == 'normal' else '')
                 + f"{' optional' if r['optional'] else ''}"
                 + (f" features={','.join(r['features'])}" if r['features'] else '') + f"  {r['top']}" for r in xs]
    text.append('== ALL EDGES (refs, top items)')
    text += [f'  {k:55} {r["refs"]:5}  {r["top"]}' for k, r in sorted(rows.items())]
    return {'summary': summary, 'details': {'edges': rows}, 'violations': [], 'text': text}


def spine(ws, cfg, done):
    """Critical path and probe paths, the longest chain, depth-driving thin edges, cycles through
    dev-dependencies and transitively redundant edges (the study's global.py and longest_chain.py)."""
    g, thin = ws.graph(), cfg.get('thin_refs', 3)
    d = depths(g)
    refs = {(r['from'], r['to']): r['refs'] for r in done['edges']['details']['edges'].values() if r['kind'] == 'normal'} \
        if 'edges' in done else {}
    start = cfg.get('start') or max(sorted(g), key=lambda n: d[n], default=None)
    path = chain(g, start, d) if start in g else []
    probes = {p: chain(g, p, d) for p in cfg.get('probes', []) if p in g}
    driving = []
    for n in sorted(g):
        for m in sorted(g[n]):
            if d[m] != d[n] - 1: continue
            rest = max((1 + d[x] for x in g[n] if x != m), default=0)
            if rest < d[n] and (n, m) in refs and refs[(n, m)] <= thin:
                driving.append({'from': n, 'to': m, 'refs': refs[(n, m)], 'depth': d[n], 'depth_if_cut': rest})
    dev_cycles = sccs(ws.graph(('normal', 'dev')))
    cl = {n: closure(g, n) for n in g}
    redundant = [[n, m] for n in sorted(g) for m in sorted(g[n]) if any(m in cl[x] for x in g[n] if x != m)]
    deepest = sorted(g, key=lambda n: (-d[n], n))[:cfg.get('top', 10)]
    summary = {'start': start, 'critical_path': path, 'longest_chain_edges': max(len(path) - 1, 0),
               'depth_driving_thin_edges': len(driving), 'dev_cycles': len(dev_cycles), 'redundant_edges': len(redundant)}
    missing = [p for p in cfg.get('probes', []) if p not in g]
    text = [f"CRITICAL PATH ({len(path) - 1 if path else 0} edges): " + ' -> '.join(path)]
    text += [f"probe {p}: " + ' -> '.join(c) for p, c in probes.items()]
    if missing: text.append('probes that are not first-party crates: ' + ', '.join(missing))
    text.append('deepest: ' + ', '.join(f'{n} ({d[n]})' for n in deepest))
    text.append(f'== DEPTH-DRIVING edges with <= {thin} refs (cutting one lowers its source\'s depth): {len(driving)}')
    text += [f"  {x['from']}(d{x['depth']}) -> {x['to']}  refs={x['refs']}  cutting gives d{x['depth_if_cut']}" for x in driving]
    text.append(f'== CYCLES through dev-dependencies: {len(dev_cycles)}')
    text += ['  ' + ', '.join(c) for c in dev_cycles]
    text.append(f'== TRANSITIVELY REDUNDANT direct edges: {len(redundant)}')
    text += [f'  {a} -> {b}' for a, b in redundant]
    return {'summary': summary,
            'details': {'probes': probes, 'deepest': {n: d[n] for n in deepest}, 'depth_driving': driving,
                        'dev_cycles': dev_cycles, 'redundant': redundant},
            'violations': [], 'text': text}


def whatif(ws, cfg, done):
    """Depth and closure per crate if every zero-reference normal edge were deleted and every test-only one
    demoted to a dev-dependency. `keep: ["a->b"]` keeps an edge the count misses (macro-emitted paths)."""
    keep = {tuple(x.split('->')) for x in cfg.get('keep', [])}
    skip = set(cfg.get('skip_from', []))
    g0 = ws.graph()
    g1 = {n: set(s) for n, s in g0.items()}
    removed = []
    for r in done['edges']['details']['edges'].values():
        a, b = r['from'], r['to']
        if r['kind'] != 'normal' or (a, b) in keep or a in skip: continue
        if r['refs'] == 0 and r.get('features'): continue  # feature-only: used through the features it enables
        why = 'zero-ref' if r['refs'] == 0 else 'test-only' if r['prod_refs'] == 0 and r['test_refs'] > 0 else None
        if why:
            g1[a].discard(b); removed.append({'from': a, 'to': b, 'why': why})
    d0, d1 = depths(g0), depths(g1)
    rows = {n: {'depth': [d0[n], d1[n]], 'closure': [len(closure(g0, n)), len(closure(g1, n))]} for n in g0}
    m0 = statistics.mean([v['closure'][0] for v in rows.values()] or [0])
    m1 = statistics.mean([v['closure'][1] for v in rows.values()] or [0])
    summary = {'removed': len(removed), 'max_depth': [max(d0.values(), default=0), max(d1.values(), default=0)],
               'mean_closure': [round(m0, 2), round(m1, 2)]}
    text = [f"removing {len(removed)} edges: max depth {summary['max_depth'][0]} -> {summary['max_depth'][1]}, "
            f"mean closure {summary['mean_closure'][0]} -> {summary['mean_closure'][1]}"]
    text += [f"  removed {x['from']} -> {x['to']} ({x['why']})" for x in removed]
    for n in sorted(g0, key=lambda n: (-d0[n], n)):
        v = rows[n]
        text.append(f"{n:28} depth {v['depth'][0]:2} -> {v['depth'][1]:2}  closure {v['closure'][0]:3} -> {v['closure'][1]:3}")
    return {'summary': summary, 'details': {'removed': removed, 'crates': rows}, 'violations': [], 'text': text}


def _names(text, alias):
    """Top-level names a crate uses from `alias::X` paths and `alias::{X, Y}` groups."""
    out = set()
    for m in re.finditer(r'\b' + re.escape(alias) + r'::(\{[^;]*?\};|[A-Za-z_][A-Za-z0-9_]*)', text, re.S):
        g = m.group(1)
        if not g.startswith('{'):
            out.add(g); continue
        depth, tok, items = 0, '', []
        for ch in g[1:]:
            if ch == '{': depth += 1
            elif ch == '}':
                if depth == 0: break
                depth -= 1
            elif ch == ',' and depth == 0:
                items.append(tok); tok = ''; continue
            if depth == 0 and ch not in '{}': tok += ch
        items.append(tok)
        out |= {i.strip().split('::')[0].strip() for i in items if re.match(r'^\s*[A-Za-z_]\w*', i)}
    return {x for x in out if re.fullmatch(r'[A-Za-z_]\w*', x)}


def hubs(ws, cfg, done):
    """For each depended-on crate, which of its top-level names each consumer crate uses, and the
    `pub mod`s no consumer names (the study's modules.py)."""
    g = ws.graph(('normal', 'dev'))
    r = reverse(g)
    chosen = cfg.get('crates') or sorted(n for n in g if r[n])
    out, text = {}, []
    for h in chosen:
        if h not in g or not ws.lib[h]: continue
        users = collections.defaultdict(set)
        for n in sorted(r[h]):
            src = ws.source(n)
            for a in ws.aliases(n, h):
                for x in _names(src, a): users[x].add(n)
        lib = next(t for t in ws.packages[h]['targets'] if t['name'].replace('-', '_') == ws.lib[h])
        declared = re.findall(r'^\s*pub(?:\([^)]*\))?\s+mod\s+(\w+)', ws.text(lib['src_path']), re.M)
        unused = [m for m in declared if m not in users]
        out[h] = {'names': {k: sorted(v) for k, v in users.items()}, 'pub_mods': declared, 'pub_mods_unnamed': unused}
        text.append(f'=== {h}: {len(declared)} pub mods, {len(users)} names used by {len(r[h])} consumer crates')
        for k, v in sorted(users.items(), key=lambda x: (-len(x[1]), x[0])):
            text.append(f"  {k:32} {len(v):3}  {','.join(sorted(v))[:150]}")
        if unused: text.append('  pub mods no consumer crate names: ' + ', '.join(unused))
    summary = {'hubs': len(out), 'pub_mods_unnamed': sum(len(x['pub_mods_unnamed']) for x in out.values())}
    return {'summary': summary, 'details': out, 'violations': [], 'text': text}


def code_closure(ws, cfg, done):
    """Rust source bytes each crate reaches: its own src/ plus every first-party crate in its normal closure.
    Read code reach, not crate count: splitting a crate adds nodes without adding code."""
    g = ws.graph()
    size = {n: ws.src_bytes(n) for n in g}
    reach = {n: size[n] + sum(size[m] for m in closure(g, n)) for n in g}
    rows = {n: {'own_kb': size[n] // 1000, 'closure_kb': reach[n] // 1000} for n in g}
    summary = {'workspace_kb': sum(size.values()) // 1000, 'total_closure_kb': sum(reach.values()) // 1000,
               'mean_closure_kb': round(statistics.mean(reach.values() or [0]) / 1e3, 1)}
    text = [f"first-party source {summary['workspace_kb']} KB; mean closure {summary['mean_closure_kb']} KB; "
            f"total closure {summary['total_closure_kb']} KB",
            f"{'crate':28} {'own KB':>7} {'closure KB':>10}"]
    text += [f"{n:28} {rows[n]['own_kb']:7} {rows[n]['closure_kb']:10}" for n in sorted(g, key=lambda n: -reach[n])]
    return {'summary': summary, 'details': {'crates': rows}, 'violations': [], 'text': text}
