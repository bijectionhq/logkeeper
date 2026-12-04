"""crate-graph: crate- and module-graph analysis of a Cargo workspace at a git revision. Compiles nothing.

  crate-graph run      [options]               every analysis; writes <out>/<analysis>.{txt,json} and report.json
  crate-graph check    [options]               the same, exit 1 when an enforced rule has a violation
  crate-graph endgame  [options] [--wave N] [--enforce]
                                               only what the endgame scorecard needs, then print it
  crate-graph diff REV_A [REV_B] [options]     run both revisions and print what changed (REV_B: HEAD)
  crate-graph tool {modgraph,deadmods,deaditems} ARGS
                                               one detector with its own arguments (its --help-less usage
                                               prints when run without arguments)
options:
  -C REPO      the git checkout to read (default: the current directory's repository)
  -r REV       the revision (default: HEAD). Its tree is exported with `git archive`; the working tree's
               changes are never measured
  -c CONFIG    the config (default: crate-graph.json at the root of REPO's checkout)
  -o OUT       the output directory (default: <repo>/target/crate-graph/<sha12>)
  --only A,B   only these analyses (and what they need)
  --keep-tree  keep the exported tree in <out>/tree after the run

The only cargo call is `cargo metadata --no-deps --offline`. Nothing reaches the network.
"""
import argparse, contextlib, io, json, os, shutil, sys, time

from . import boundaries as boundaries_mod, config, crates, deaditems, deadmods, endgame, god_objects, modgraph
from .workspace import Workspace, cargo_metadata, export, git

ORDER = ['crates', 'edges', 'spine', 'whatif', 'hubs', 'closure', 'boundaries', 'god_objects',
         'modgraph', 'deadmods', 'deaditems', 'endgame']
NEEDS = {'spine': ['edges'], 'whatif': ['edges'], 'endgame': ['boundaries', 'modgraph']}
DETECTORS = {'modgraph': modgraph, 'deadmods': deadmods, 'deaditems': deaditems}
DIFF_DEFAULT = ['crates', 'edges', 'spine', 'closure', 'boundaries', 'god_objects']


def selected(only):
    want = set(only or ORDER)
    unknown = want - set(ORDER)
    if unknown: sys.exit(f'unknown analyses: {", ".join(sorted(unknown))}; known: {", ".join(ORDER)}')
    for a in list(want):
        want |= set(NEEDS.get(a, []))
    return [a for a in ORDER if a in want]


def run_detector(name, argv, json_path):
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        DETECTORS[name].main(argv + ['--json', json_path])
    with open(json_path) as f:
        data = json.load(f)
    os.remove(json_path)
    with open(argv[0]) as f:
        root = json.load(f)['workspace_root']
    outside = sorted(foreign_paths(data, os.path.realpath(root)))
    if outside:
        raise RuntimeError(f'{name} reported paths outside the analysed checkout {root}: {outside[:5]}')
    return buf.getvalue().splitlines(), data


def foreign_paths(data, root):
    """Absolute paths in a detector's output that are not under the analysed checkout `root`."""
    if isinstance(data, dict):
        for v in data.values(): yield from foreign_paths(v, root)
    elif isinstance(data, list):
        for v in data: yield from foreign_paths(v, root)
    elif isinstance(data, str) and os.path.isabs(data) and os.sep in data[1:]:
        path = os.path.realpath(data.split(':')[0])
        if path != root and not path.startswith(root + os.sep): yield data


def output_names(out):
    """The files a previous run wrote in `out`: analysis outputs, report.json and metadata.json."""
    names = set(ORDER) | {'report', 'metadata'}
    for f in sorted(os.listdir(out)) if os.path.isdir(out) else []:
        base, ext = os.path.splitext(f)
        if ext in ('.txt', '.json') and (base in names or base.split('-')[0] in DETECTORS):
            yield f


def liveness(ws, cfg, out, meta_path, which):
    """modgraph, deadmods or deaditems once per configured liveness run."""
    lv = cfg.get('liveness', {})
    runs = lv.get('runs') or [{'name': 'bins', 'api_roots': []}]
    base = [meta_path] + [x for d in cfg['workspace']['ignore_dirs'] for x in ('--ignore-dir', d)]
    if cfg['workspace']['proof_dirs']: base += ['--proof-dir', cfg['workspace']['proof_dirs'][0]]
    results = {}
    for r in runs:
        roots = ws.first_party if r['api_roots'] == 'members' else r['api_roots']
        argv = base + [x for n in roots for x in ('--api-root', n)]
        argv += [x for g in lv.get('reference_roots', []) for x in ('--reference-root', g)]
        if which == 'modgraph':
            argv += ['--top', str(lv.get('top', 20))]
            rules = config.resolve(cfg, lv.get('module_rules', []), ws.root)
            if rules:
                path = os.path.join(out, '.module-rules.json')
                with open(path, 'w') as f: json.dump(rules, f)
                argv += ['--rules', path]
        else:
            argv += [x for d in lv.get('skip_dirs', []) for x in ('--skip-dir', d)]
            if lv.get('proof_bindings'):
                spec = lv['proof_bindings']
                argv += ['--proof-bindings', os.path.join(ws.root, spec[5:]) if spec.startswith('tree:')
                         else os.path.join(cfg['_dir'], spec)]
        text, data = run_detector(which, argv, os.path.join(out, f'.{which}-{r["name"]}.json'))
        results[f"{which}-{r['name']}"] = summarize(which, data, text, rules if which == 'modgraph' else [])
    if os.path.exists(os.path.join(out, '.module-rules.json')): os.remove(os.path.join(out, '.module-rules.json'))
    return results


def summarize(which, data, text, rules):
    if which == 'modgraph':
        states = {}
        for m in data['modules']: states[m['state']] = states.get(m['state'], 0) + 1
        enforce = {r['id']: r.get('enforce', True) for r in rules}
        summary = {'modules': len(data['modules']), 'states': states,
                   'cycles': {k: len(v) for k, v in data['cycles'].items()},
                   'rule_violations': {r['id']: len(r['violations']) for r in data['rules']}}
        violations = [{'rule': r['id'], 'message': f'{v[0]} -> {v[1]} refs={v[2]}', 'enforce': enforce.get(r['id'], True)}
                      for r in data['rules'] for v in r['violations']]
    else:
        summary = {k: len(data[k]) for k in ('dead', 'test_only', 'proof_only', 'referenced') if k in data}
        summary['dead_lines'] = sum(d.get('lines', 0) for d in data.get('dead', []))
        if 'orphans' in data: summary['orphans'] = len(data['orphans'])
        if data.get('referenced_orphans'): summary['referenced_orphans'] = len(data['referenced_orphans'])
        if data.get('blanket_reference_files'): summary['blanket_reference_files'] = [b['file'] for b in data['blanket_reference_files']]
        violations = []
    return {'summary': summary, 'details': data, 'violations': violations, 'text': text}


def analyse(args, cfg, rev, out):
    repo = git(args.repo or os.getcwd(), 'rev-parse', '--show-toplevel')
    sha = git(repo, 'rev-parse', '--verify', rev + '^{commit}')
    out = os.path.abspath(out or os.path.join(repo, 'target', 'crate-graph', sha[:12]))
    os.makedirs(out, exist_ok=True)
    for f in output_names(out):  # an output directory holds one run: never a previous run's (or checkout's) files
        os.remove(os.path.join(out, f))
    tree = os.path.join(out, 'tree')
    t0 = time.time()
    export(repo, sha, tree)
    meta_text = cargo_metadata(tree, cfg['workspace'].get('manifest', 'Cargo.toml'))
    meta_path = os.path.join(out, 'metadata.json')
    with open(meta_path, 'w') as f: f.write(meta_text)
    meta = json.loads(meta_text)
    wcfg = cfg['workspace']
    ws = Workspace(meta, wcfg.get('first_party'), wcfg['ignore_dirs'])
    done = {'_config': cfg}
    load = lambda spec: config.resolve(cfg, spec, tree)
    for a in selected(args.only):
        t = time.time()
        if a in DETECTORS:
            done.update(liveness(ws, cfg, out, meta_path, a))
        elif a == 'boundaries':
            done[a] = boundaries_mod.boundaries(ws, cfg.get('boundaries', []), done, load)
        elif a == 'god_objects':
            done[a] = god_objects.god_objects(ws, cfg.get('god_objects', {}), done)
        elif a == 'endgame':
            eg = load(cfg['endgame']) if 'endgame' in cfg else None
            if eg is None: continue
            run = eg.get('modgraph_run') or (cfg.get('liveness', {}).get('runs') or [{'name': 'bins'}])[0]['name']
            done[a] = endgame.scorecard(meta, done[f'modgraph-{run}']['details'], eg, getattr(args, 'wave', 0) or 0,
                                        ws.first_party, done.get('boundaries', {}).get('details'))
        else:
            fn = {'closure': crates.code_closure}.get(a) or getattr(crates, a)
            done[a] = fn(ws, cfg.get(a, {}), done)
        print(f'  {a:12} {time.time() - t:6.1f}s', file=sys.stderr)
    del done['_config']
    for name, r in done.items():
        with open(os.path.join(out, name + '.txt'), 'w') as f: f.write('\n'.join(r['text']) + '\n')
        with open(os.path.join(out, name + '.json'), 'w') as f:
            json.dump({'analysis': name, 'revision': sha, 'summary': r['summary'], 'violations': r['violations'],
                       'details': r['details']}, f, indent=1, default=sorted)
    report = {'revision': sha, 'checkout': repo, 'config': os.path.relpath(cfg['_path'], repo) if cfg['_path'].startswith(repo) else cfg['_path'],
              'name': cfg.get('name'), 'seconds': round(time.time() - t0, 1),
              'analyses': {n: {'summary': r['summary'], 'violations': len(r['violations']),
                               'enforced_violations': sum(1 for v in r['violations'] if v['enforce'])} for n, r in done.items()},
              'violations': [dict(v, analysis=n) for n, r in done.items() for v in r['violations']]}
    with open(os.path.join(out, 'report.json'), 'w') as f: json.dump(report, f, indent=1, default=sorted)
    if not args.keep_tree: shutil.rmtree(tree, ignore_errors=True)
    return report, done, out


def print_summary(report, out):
    print(f"crate-graph {report['name'] or ''} at {report['revision'][:12]}: outputs in {out}")
    for n, a in report['analyses'].items():
        s = json.dumps(a['summary'], default=sorted)
        print(f"  {n:16} {a['violations']:5} violations ({a['enforced_violations']} enforced)  {s[:160]}")


def diff(a, b):
    """What changed between two reports: summaries side by side, violations added and removed."""
    lines, out = [], {'from': a['revision'], 'to': b['revision'], 'summaries': {}, 'added': [], 'removed': []}
    for n in sorted(set(a['analyses']) | set(b['analyses'])):
        sa = a['analyses'].get(n, {}).get('summary', {}); sb = b['analyses'].get(n, {}).get('summary', {})
        changed = {k: [sa.get(k), sb.get(k)] for k in sorted(set(sa) | set(sb), key=str) if sa.get(k) != sb.get(k)}
        out['summaries'][n] = changed
        if changed:
            lines.append(f'== {n}')
            lines += [f'  {k}: {json.dumps(v[0], default=sorted)[:100]} -> {json.dumps(v[1], default=sorted)[:100]}' for k, v in changed.items()]
    key = lambda v: (v['analysis'], v['rule'], v['message'])
    va, vb = {key(v) for v in a['violations']}, {key(v) for v in b['violations']}
    out['added'] = [list(k) for k in sorted(vb - va)]
    out['removed'] = [list(k) for k in sorted(va - vb)]
    lines.append(f"== violations: {len(out['added'])} added, {len(out['removed'])} removed")
    lines += [f'  + {k[0]} {k[1]}: {k[2]}' for k in out['added']] + [f'  - {k[0]} {k[1]}: {k[2]}' for k in out['removed']]
    return out, lines


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if argv[:1] == ['tool']:
        if len(argv) < 2 or argv[1] not in DETECTORS: sys.exit(__doc__)
        DETECTORS[argv[1]].main(argv[2:])
        return 0
    p = argparse.ArgumentParser(prog='crate-graph', usage=__doc__, add_help=True)
    p.add_argument('command', choices=['run', 'check', 'endgame', 'diff'])
    p.add_argument('revs', nargs='*')
    p.add_argument('-C', dest='repo')
    p.add_argument('-r', dest='rev', default='HEAD')
    p.add_argument('-c', dest='config')
    p.add_argument('-o', dest='out')
    p.add_argument('--only', type=lambda s: [x for x in s.split(',') if x])
    p.add_argument('--keep-tree', action='store_true')
    p.add_argument('--wave', type=int, default=0)
    p.add_argument('--enforce', action='store_true')
    args = p.parse_args(argv)
    if not args.config:
        args.config = os.path.join(git(args.repo or os.getcwd(), 'rev-parse', '--show-toplevel'), 'crate-graph.json')
    try:
        cfg = config.load(args.config)
    except (OSError, config.ConfigError, json.JSONDecodeError) as e:
        sys.exit(f'crate-graph: {e}')

    if args.command == 'diff':
        if not 1 <= len(args.revs) <= 2: sys.exit('diff takes REV_A [REV_B]')
        args.only = args.only or DIFF_DEFAULT
        reports = []
        for rev in (args.revs + ['HEAD'])[:2]:
            out = os.path.join(args.out, rev.replace('/', '_')) if args.out else None
            reports.append(analyse(args, cfg, rev, out)[0])
        result, lines = diff(*reports)
        print(f"crate-graph diff {result['from'][:12]} -> {result['to'][:12]}")
        print('\n'.join(lines))
        if args.out:
            with open(os.path.join(args.out, 'diff.json'), 'w') as f: json.dump(result, f, indent=1)
        return 0
    if args.revs: sys.exit(f'{args.command} takes no positional revision; use -r REV')
    if args.command == 'endgame':
        if 'endgame' not in cfg: sys.exit(f"crate-graph: {args.config} has no endgame")
        args.only = ['endgame']
    report, done, out = analyse(args, cfg, args.rev, args.out)
    if args.command == 'endgame':
        print('\n'.join(done['endgame']['text']))
        return 1 if args.enforce and done['endgame']['summary']['enforce_failures'] else 0
    print_summary(report, out)
    if args.command == 'check':
        bad = [v for v in report['violations'] if v['enforce']]
        for v in bad: print(f"  FAIL {v['analysis']} {v['rule']}: {v['message']}")
        return 1 if bad else 0
    return 0
