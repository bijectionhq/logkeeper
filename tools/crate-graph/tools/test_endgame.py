#!/usr/bin/env python3
"""Fixture test for metrics/endgame.py: python3 -I test_endgame.py (prints PASS or FAIL).

A synthetic workspace (law <- contract <- app, testkit dev-only) and a synthetic modgraph run; every rule
kind is checked for pass, fail and pending, and the --enforce exit status for a failing and a clean gate."""
import json, os, subprocess, sys, tempfile
from pathlib import Path

here = os.path.dirname(os.path.abspath(__file__))
ENDGAME = os.path.join(here, '..', 'metrics', 'endgame.py')


def pkg(root, name, deps, src='pub fn f() {}\n', bins=()):
    d = root / name / 'src'; d.mkdir(parents=True)
    (d / 'lib.rs').write_text(src)
    targets = [{'kind': ['lib'], 'name': name.replace('-', '_'), 'src_path': str(d / 'lib.rs')}]
    for b in bins:
        (d / 'main.rs').write_text('fn main() {\n}\n')
        targets.append({'kind': ['bin'], 'name': b, 'src_path': str(d / 'main.rs')})
    return {'id': name, 'name': name, 'manifest_path': str(root / name / 'Cargo.toml'), 'targets': targets,
            'dependencies': [{'name': n, 'kind': k, 'rename': None, 'optional': False} for n, k in deps]}


def mod(mid, lines, defs=None, test=False):
    return {'id': mid, 'lines': lines, 'test': test, 'defs': defs or {}}


def rule(rid, kind, **kw):
    return dict({'id': rid, 'name': rid, 'kind': kind}, **kw)


RULES = [
    rule('pend-crate', 'closure_excludes', **{'from': ['ghost'], 'exclude': ['app'], 'requires': ['ghost']}),
    rule('pend-wave', 'max_depth', max=0, wave=2),
    rule('excl-fail', 'closure_excludes', **{'from': ['app'], 'exclude': ['law']}),
    rule('excl-pass', 'closure_excludes', **{'from': ['law'], 'exclude': ['app']}),
    rule('eq-pass', 'closure_equals', crate='contract', equals=['law']),
    rule('eq-fail', 'closure_equals', crate='app', equals=['contract']),
    rule('nodeps-pass', 'no_deps', crate='law', forbid_any_kind=['tokio'], source_forbid=[r'\basync\b', r'\bstd::fs\b']),
    rule('nodeps-fail', 'no_deps', crate='dirty', forbid_any_kind=['tokio'], source_forbid=[r'\basync\b', r'\bstd::fs\b']),
    rule('dev-pass', 'dev_only', crate='testkit'),
    rule('dev-fail', 'dev_only', crate='contract'),
    rule('def-pass', 'defined_only_in', owner='contract', items=['Caller'], modrules=['r-ok']),
    rule('def-fail', 'defined_only_in', owner='contract', items=['Thing']),
    rule('mod-report', 'modrules', ids=['r-bad'], enforce=False),
    rule('ns-fail', 'no_module_named', segments=['stream']),
    rule('facade-fail', 'facade'),
    rule('facade-ns-pass', 'facade', namespaces={'app': {'app::stream': 'a deliberate namespace'}}),
    rule('depth-pass', 'max_depth', max=4),
    rule('depth-prod-pass', 'max_depth', max=2, over='production'),
    rule('depth-all-fail', 'max_depth', max=2),
    rule('cycles-pass', 'module_cycles', max=0),
    rule('unnamed-report', 'unnamed_pub', max=0, enforce=False),
    rule('unnamed-api-pass', 'unnamed_pub', max=0, api={'app': [{'items': ['a', 'b', 'c'], 'why': 'named by a consumer'}]}),
]
WANT = {'pend-crate': 'pending', 'pend-wave': 'pending', 'excl-fail': 'fail', 'excl-pass': 'pass',
        'eq-pass': 'pass', 'eq-fail': 'fail', 'nodeps-pass': 'pass', 'nodeps-fail': 'fail',
        'dev-pass': 'pass', 'dev-fail': 'fail', 'def-pass': 'pass', 'def-fail': 'fail',
        'mod-report': 'fail', 'ns-fail': 'fail', 'facade-fail': 'fail', 'depth-pass': 'pass',
        'depth-prod-pass': 'pass', 'depth-all-fail': 'fail', 'cycles-pass': 'pass', 'unnamed-report': 'fail',
        'facade-ns-pass': 'pass', 'unnamed-api-pass': 'pass'}
GATE = sorted(k for k, v in WANT.items() if v == 'fail' and k not in ('mod-report', 'unnamed-report'))

with tempfile.TemporaryDirectory(prefix='endgame-fixture-') as directory:
    t = Path(directory)
    pk = [pkg(t, 'law', [('proptest', 'dev')]),
          pkg(t, 'contract', [('law', None)]),
          pkg(t, 'app', [('contract', None), ('testkit', 'dev')], bins=['app']),
          pkg(t, 'testkit', [('app', None)]),
          pkg(t, 'dirty', [('tokio', 'dev')], src='use std::fs;\npub async fn f() {}\n#[cfg(test)]\nmod t {}\n')]
    meta = {'workspace_members': [p['id'] for p in pk], 'packages': pk}
    mg = {'modules': [mod('law', 10), mod('contract', 20), mod('contract::id', 30, {'Caller': ['struct', 'pub']}),
                      mod('contract::id::tests', 99, {'Caller': ['struct', '']}, test=True),
                      mod('contract::thing', 5, {'Thing': ['enum', 'pub']}),
                      mod('app', 5), mod('app::stream', 40, {'Thing': ['struct', 'pub']}), mod('app::rules', 60),
                      mod('testkit', 7), mod('dirty', 3)],
          'cycles': {'all production use edges': []},
          'surface': {'contract': {'pub_items': 3, 'pub_items_named_outside': 3, 'named_outside_not_at_root': [],
                                   'pub_items_never_named_outside': []},
                      'app': {'pub_items': 4, 'pub_items_named_outside': 1, 'named_outside_not_at_root': ['app::stream::Thing'],
                              'named_outside_in_namespace': {'app::stream::Thing': 'app::stream'},
                              'pub_items_never_named_outside': ['app::a', 'app::b', 'app::c']}},
          'rules': [{'id': 'r-ok', 'violations': []}, {'id': 'r-bad', 'violations': [['a', 'b', 1, [], []]]}]}
    cfg = {'targets': [{'crate': c, 'job': c} for c in ('law', 'contract', 'app', 'testkit', 'server')],
           'waves': [{'n': 1, 'name': 'one', 'status': 'done'}, {'n': 2, 'name': 'two', 'status': 'todo'}],
           'map': [{'module': 'app::rules', 'to': 'law'}, {'bin': 'app:app', 'to': 'server'}],
           'items': [{'item': 'Caller', 'to': 'contract'}, {'item': 'Thing', 'to': 'contract'}],
           'production': ['law', 'contract', 'app'], 'rules': RULES}
    clean = dict(cfg, rules=[r for r in RULES if WANT[r['id']] != 'fail' or r.get('enforce') is False])
    for name, obj in (('meta.json', meta), ('mg.json', mg), ('cfg.json', cfg), ('clean.json', clean)):
        (t / name).write_text(json.dumps(obj))

    def run(rules, *args):
        out = t / 'out.json'
        p = subprocess.run([sys.executable, '-I', ENDGAME, str(t / 'meta.json'), str(t / 'mg.json'), str(t / rules),
                            '--json', str(out), *args], capture_output=True, text=True)
        if p.returncode not in (0, 1): raise RuntimeError(p.stdout + p.stderr)
        return p.returncode, json.loads(out.read_text()), p.stdout

    code, rep, text = run('cfg.json')
    got = {r['id']: r['status'] for r in rep['rules']}
    enforce_code, enforce_rep, _ = run('cfg.json', '--enforce')
    clean_code, clean_rep, _ = run('clean.json', '--enforce')
    _, wave_rep, _ = run('cfg.json', '--wave', '2')
    states = {r['unit']: r['state'] for r in rep['map']}
    items = {i['item']: i['state'] for i in rep['items']}
    checks = {
        'statuses': got == WANT,
        'default exit 0': code == 0,
        'enforce exit 1 on failing rules': enforce_code == 1 and sorted(enforce_rep['enforce_failures']) == GATE,
        'enforce exit 0 when only pending or report rules fail': clean_code == 0 and not clean_rep['enforce_failures'],
        '--wave lifts the wave gate': {r['id']: r['status'] for r in wave_rep['rules']}['pend-wave'] == 'fail',
        'pending still measured': next(r for r in rep['rules'] if r['id'] == 'pend-wave')['measured'] == 'fail',
        'reason names the missing crate': 'ghost' in next(r for r in rep['rules'] if r['id'] == 'pend-crate')['reason'],
        'map': states == {'law': 'in place', 'contract': 'in place', 'contract::id': 'in place', 'contract::thing': 'in place',
                          'app': 'in place', 'app::stream': 'in place', 'app::rules': 'to move', 'testkit': 'in place',
                          'dirty': 'unmapped', 'app[bin app]': 'to move'},
        'items': items == {'Caller': 'in place', 'Thing': 'to move'},
        'progress': rep['lines_mapped'] == 10 + 20 + 30 + 5 + 5 + 40 + 60 + 7 + 2 and rep['lines_placed'] == 117,
        'targets': [x['exists'] for x in rep['targets']] == [True, True, True, True, False],
        'scorecard text': 'ENDGAME SCORECARD' in text and 'enforce: FAIL' in text,
    }
bad = [k for k, v in checks.items() if not v]
print('PASS' if not bad else f'FAIL {bad}\n{json.dumps(rep, indent=1)}')
sys.exit(1 if bad else 0)
