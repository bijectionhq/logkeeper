"""The endgame scorecard (ported from the study's test_endgame.py): a synthetic workspace (law <- contract <- app,
testkit dev-only) and a synthetic modgraph run; every rule kind is checked for pass, fail and pending, and the
enforce gate for a failing and a clean rule set."""
import tempfile, unittest
from pathlib import Path

from crate_graph import endgame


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
    rule('facade-ns-fail', 'facade', namespaces={'app': {'app::other': 'declares another module'}}),
    rule('depth-pass', 'max_depth', max=4),
    rule('cycles-pass', 'module_cycles', max=0),
    rule('unnamed-report', 'unnamed_pub', max=0, enforce=False),
    rule('unnamed-api-pass', 'unnamed_pub', max=0, api={'app': [{'items': ['a', 'b', 'c'], 'why': 'named by a consumer'}]}),
    rule('unnamed-api-fail', 'unnamed_pub', max=0, api={'app': [{'items': ['a', 'b'], 'why': 'named by a consumer'}]}),
    rule('bound-pass', 'boundaries', policy='clean'),
    rule('bound-fail', 'boundaries', policy='dirty'),
    rule('within-fail', 'members_within', allow=['testkit']),
    rule('within-pass', 'members_within', allow=['dirty']),
]
WANT = {'pend-crate': 'pending', 'pend-wave': 'pending', 'excl-fail': 'fail', 'excl-pass': 'pass',
        'eq-pass': 'pass', 'eq-fail': 'fail', 'nodeps-pass': 'pass', 'nodeps-fail': 'fail',
        'dev-pass': 'pass', 'dev-fail': 'fail', 'def-pass': 'pass', 'def-fail': 'fail',
        'mod-report': 'fail', 'ns-fail': 'fail', 'facade-fail': 'fail', 'depth-pass': 'pass',
        'cycles-pass': 'pass', 'unnamed-report': 'fail', 'bound-pass': 'pass', 'bound-fail': 'fail',
        'within-fail': 'fail', 'within-pass': 'pass', 'facade-ns-pass': 'pass', 'facade-ns-fail': 'fail',
        'unnamed-api-pass': 'pass', 'unnamed-api-fail': 'fail'}
GATE = sorted(k for k, v in WANT.items() if v == 'fail' and k not in ('mod-report', 'unnamed-report'))
BOUNDARIES = {'clean': {'findings': [{'rule': 'z', 'kind': 'stale', 'message': 'x matches no package'}]},
              'dirty': {'findings': [{'rule': 'b1', 'kind': 'direct', 'message': 'app -> law (normal)'}]}}


class EndgameTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        t = Path(cls.tmp.name)
        pk = [pkg(t, 'law', [('proptest', 'dev')]),
              pkg(t, 'contract', [('law', None)]),
              pkg(t, 'app', [('contract', None), ('testkit', 'dev')], bins=['app']),
              pkg(t, 'testkit', [('app', None)]),
              pkg(t, 'dirty', [('tokio', 'dev')], src='use std::fs;\npub async fn f() {}\n#[cfg(test)]\nmod t {}\n')]
        cls.meta = {'workspace_members': [p['id'] for p in pk], 'packages': pk}
        cls.mg = {'modules': [mod('law', 10), mod('contract', 20), mod('contract::id', 30, {'Caller': ['struct', 'pub']}),
                              mod('contract::id::tests', 99, {'Caller': ['struct', '']}, test=True),
                              mod('contract::thing', 5, {'Thing': ['enum', 'pub']}),
                              mod('app', 5), mod('app::stream', 40, {'Thing': ['struct', 'pub']}), mod('app::rules', 60),
                              mod('testkit', 7), mod('dirty', 3)],
                  'cycles': {'all production use edges': []},
                  'surface': {'contract': {'pub_items': 3, 'pub_items_named_outside': 3, 'named_outside_not_at_root': [],
                                           'pub_items_never_named_outside': []},
                              'app': {'pub_items': 4, 'pub_items_named_outside': 1,
                                      'named_outside_not_at_root': ['app::stream::Thing'],
                                      'named_outside_in_namespace': {'app::stream::Thing': 'app::stream'},
                                      'pub_items_never_named_outside': ['app::a', 'app::b', 'app::c']}},
                  'rules': [{'id': 'r-ok', 'violations': []}, {'id': 'r-bad', 'violations': [['a', 'b', 1, [], []]]}]}
        cls.cfg = {'targets': [{'crate': c, 'job': c} for c in ('law', 'contract', 'app', 'testkit', 'server')],
                   'waves': [{'n': 1, 'name': 'one', 'status': 'done'}, {'n': 2, 'name': 'two', 'status': 'todo'}],
                   'map': [{'module': 'app::rules', 'to': 'law'}, {'bin': 'app:app', 'to': 'server'},
                           {'crate': 'dirty', 'to': 'contract'}],
                   'items': [{'item': 'Caller', 'to': 'contract'}, {'item': 'Thing', 'to': 'contract'}],
                   'production': ['law', 'contract', 'app'], 'rules': RULES}

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def score(self, cfg, wave=0):
        return endgame.scorecard(self.meta, self.mg, cfg, wave, boundaries=BOUNDARIES)

    def test_statuses(self):
        r = self.score(self.cfg)
        self.assertEqual({x['id']: x['status'] for x in r['details']['rules']}, WANT)
        rules = {x['id']: x for x in r['details']['rules']}
        self.assertEqual(rules['pend-wave']['measured'], 'fail')  # pending is still measured
        self.assertIn('ghost', rules['pend-crate']['reason'])
        self.assertIn('dirty', rules['within-fail']['evidence'])
        self.assertIn('through declared namespaces: app::stream 1', rules['facade-ns-pass']['evidence'])
        self.assertIn('3 more are declared API', rules['unnamed-api-pass']['evidence'])
        self.assertIn('unnamed: app::c', rules['unnamed-api-fail']['evidence'])

    def test_gate(self):
        r = self.score(self.cfg)
        self.assertEqual(sorted(r['summary']['enforce_failures']), GATE)
        self.assertIn('enforce: FAIL', '\n'.join(r['text']))
        clean = dict(self.cfg, rules=[x for x in RULES if WANT[x['id']] != 'fail' or x.get('enforce') is False])
        self.assertEqual(self.score(clean)['summary']['enforce_failures'], [])

    def test_wave_lifts_the_wave_gate(self):
        r = self.score(self.cfg, wave=2)
        self.assertEqual({x['id']: x['status'] for x in r['details']['rules']}['pend-wave'], 'fail')

    def test_map_items_progress_targets(self):
        r = self.score(self.cfg)
        states = {x['unit']: x['state'] for x in r['details']['map']}
        self.assertEqual(states, {'law': 'in place', 'contract': 'in place', 'contract::id': 'in place',
                                  'contract::thing': 'in place', 'app': 'in place', 'app::stream': 'in place',
                                  'app::rules': 'to move', 'testkit': 'in place', 'dirty': 'to move',
                                  'app[bin app]': 'to move'})
        self.assertEqual({i['item']: i['state'] for i in r['details']['items']}, {'Caller': 'in place', 'Thing': 'to move'})
        self.assertEqual(r['summary']['lines_mapped'], 10 + 20 + 30 + 5 + 5 + 40 + 60 + 7 + 3 + 2)
        self.assertEqual(r['summary']['lines_placed'], 117)
        self.assertEqual([x['exists'] for x in r['details']['targets']], [True, True, True, True, False])
        self.assertIn('ENDGAME SCORECARD', r['text'][0])


if __name__ == '__main__':
    unittest.main()
