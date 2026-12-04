"""Fixture tests for config loading and at least one rule or finding of each analysis, on a synthetic workspace
(files on disk, `cargo metadata` JSON built by hand), plus one end-to-end CLI run on a throwaway git repository."""
import contextlib, io, json, os, shutil, subprocess, sys, tempfile, unittest
from pathlib import Path

from crate_graph import boundaries, cli, config, crates, god_objects
from crate_graph.workspace import Workspace

SOURCES = {
    # app -> core -> base; app -> base is redundant; app -> unused is never named; app -> helper only in tests
    'crates/app/src/lib.rs': 'use core::Engine;\npub fn run() { base::id(); core::Engine::go(); }\n'
                             '#[cfg(test)]\nmod t { fn x() { helper::h(); } }\n',
    'crates/core/src/lib.rs': 'pub mod engine;\npub use engine::Engine;\npub fn f() { base::id(); }\n',
    'crates/core/src/engine.rs': 'pub struct Engine;\nimpl Engine {\n pub fn go() {}\n pub fn a() {}\n pub fn b() {}\n}\n',
    'crates/base/src/lib.rs': 'pub fn id() {}\npub mod unused_mod {}\n',
    'crates/unused/src/lib.rs': 'pub fn u() {}\n',
    'crates/helper/src/lib.rs': 'pub fn h() {}\n',
    'services/bin/src/main.rs': 'fn main() { app::run(); }\n',
    'vendor/v/src/lib.rs': 'pub fn v() {}\n',
    'external/x/src/lib.rs': 'pub fn x() {}\n',
}
DEPS = {'app': [('core', None), ('base', None), ('unused', None), ('helper', None)],
        'core': [('base', None), ('app', 'dev')], 'base': [], 'unused': [], 'helper': [],
        'bin': [('app', None), ('x', None)], 'v': [], 'x': []}
DIRS = {'app': 'crates/app', 'core': 'crates/core', 'base': 'crates/base', 'unused': 'crates/unused',
        'helper': 'crates/helper', 'bin': 'services/bin', 'v': 'vendor/v', 'x': 'external/x'}


def write_workspace(root):
    for path, text in SOURCES.items():
        p = root / path; p.parent.mkdir(parents=True, exist_ok=True); p.write_text(text)
    pkgs = []
    for n, d in DIRS.items():
        kind, src = (['bin'], 'main.rs') if n == 'bin' else (['lib'], 'lib.rs')
        (root / d / 'Cargo.toml').write_text(
            f'[package]\nname = "{n}"\nversion = "0.0.0"\nedition = "2021"\n\n[dependencies]\n'
            + ''.join(f'{t} = {{ path = "{os.path.relpath(root / DIRS[t], root / d)}" }}\n' for t, k in DEPS[n] if k is None)
            + '\n[dev-dependencies]\n'
            + ''.join(f'{t} = {{ path = "{os.path.relpath(root / DIRS[t], root / d)}" }}\n' for t, k in DEPS[n] if k == 'dev'))
        pkgs.append({'id': n, 'name': n, 'manifest_path': str(root / d / 'Cargo.toml'),
                     'targets': [{'kind': kind, 'name': n, 'src_path': str(root / d / 'src' / src)}],
                     'dependencies': [{'name': t, 'kind': k, 'rename': None, 'optional': False,
                                       'path': str(root / DIRS[t])} for t, k in DEPS[n]]})
    (root / 'Cargo.toml').write_text('[workspace]\nresolver = "2"\nmembers = [' + ', '.join(f'"{d}"' for d in DIRS.values()) + ']\n')
    return {'workspace_root': str(root), 'workspace_members': list(DIRS), 'packages': pkgs}


class Fixture(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.root = Path(cls.tmp.name)
        cls.meta = write_workspace(cls.root)
        cls.ws = Workspace(cls.meta, ['crates', 'services'])

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()


class ConfigTest(unittest.TestCase):
    def write(self, d, obj):
        p = Path(d) / 'crate-graph.json'; p.write_text(json.dumps(obj)); return str(p)

    def test_load_and_resolve(self):
        with tempfile.TemporaryDirectory() as d:
            (Path(d) / 'rules.json').write_text('[1]')
            (Path(d) / 'tree').mkdir(); (Path(d) / 'tree' / 'p.json').write_text('{"a": 2}')
            cfg = config.load(self.write(d, {'format': 1, 'workspace': {'first_party': ['crates']},
                                             'boundaries': [{'name': 'b', 'policy': 'tree:p.json'}]}))
            self.assertEqual(cfg['workspace']['proof_dirs'], [])
            self.assertEqual(config.resolve(cfg, 'rules.json', d + '/tree'), [1])
            self.assertEqual(config.resolve(cfg, 'tree:p.json', d + '/tree'), {'a': 2})
            self.assertEqual(config.resolve(cfg, {'inline': True}, d), {'inline': True})

    def test_rejects(self):
        bad = [{'format': 2}, {'format': 1, 'nope': 1}, {'format': 1, 'spine': {'start': 'a', 'typo': 1}},
               {'format': 1, 'boundaries': [{'name': 'b'}]},
               {'format': 1, 'liveness': {'runs': [{'name': 'r', 'api_roots': 'all'}]}}]
        with tempfile.TemporaryDirectory() as d:
            for obj in bad:
                with self.assertRaises(config.ConfigError, msg=obj):
                    config.load(self.write(d, obj))


class CrateAnalysesTest(Fixture):
    def test_crates_and_first_party(self):
        r = crates.crates(self.ws, {}, {})
        self.assertEqual(r['details']['not_first_party'], ['v', 'x'])
        self.assertEqual(r['details']['crates']['bin']['depth'], 3)
        self.assertEqual(r['summary']['max_depth'], 3)

    def test_edges_spine_whatif(self):
        done = {'edges': crates.edges(self.ws, {'thin_refs': 1}, {})}
        e = done['edges']['details']['edges']
        self.assertEqual(e['app->unused:normal']['refs'], 0)
        self.assertEqual((e['app->helper:normal']['prod_refs'], e['app->helper:normal']['test_refs']), (0, 1))
        self.assertEqual(done['edges']['summary']['test_only'], 1)
        s = crates.spine(self.ws, {'probes': ['core']}, done)
        self.assertEqual(s['summary']['critical_path'], ['bin', 'app', 'core', 'base'])
        self.assertIn(['app', 'base'], s['details']['redundant'])
        self.assertEqual(s['details']['dev_cycles'], [['app', 'core']])
        w = crates.whatif(self.ws, {'keep': ['app->helper']}, done)
        self.assertEqual([(x['from'], x['to'], x['why']) for x in w['details']['removed']], [('app', 'unused', 'zero-ref')])

    def test_hubs_and_closure(self):
        h = crates.hubs(self.ws, {}, {})
        self.assertEqual(h['details']['core']['names']['Engine'], ['app'])
        self.assertEqual(h['details']['base']['pub_mods_unnamed'], ['unused_mod'])
        c = crates.code_closure(self.ws, {}, {})
        self.assertEqual(c['details']['crates']['base']['own_kb'], 0)
        self.assertEqual(set(c['details']['crates']), set(self.ws.first_party))


class BoundariesTest(Fixture):
    POLICY = {'format': 1, 'zones': {'top': ['app', 'bin'], 'low': ['core', 'base']},
              'production_source_deny': ['external'],
              'boundaries': [
                  {'id': 'low-only-low', 'from': ['@low'], 'to': ['@low'], 'context': 'product', 'graphs': ['declared'],
                   'direct_allow': 'to'},
                  {'id': 'only-app-names-helper', 'from': ['bin'], 'to': ['helper'], 'context': 'product',
                   'graphs': ['declared'], 'direct_allow': 'from'},
                  {'id': 'no-dev-app', 'from': ['core'], 'to': ['app'], 'context': 'product', 'graphs': ['declared'],
                   'direct_deny': ['dev-dependencies']},
                  {'id': 'bin-never-reaches-base', 'from': ['bin'], 'to': ['base', 'ghost'], 'context': 'product',
                   'graphs': ['declared', 'resolved']}]}

    def test_every_finding_kind(self):
        found = boundaries.check(self.ws, self.POLICY, ['crates', 'services'], ['verification'])
        got = {(f['kind'], f['rule'], f['message']) for f in found}
        self.assertIn(('direct', 'low-only-low', 'core -> app (dev)'), got)
        self.assertIn(('direct', 'only-app-names-helper', 'app -> helper (normal)'), got)
        self.assertIn(('direct', 'no-dev-app', 'core -> app (dev)'), got)
        self.assertIn(('closure', 'bin-never-reaches-base', 'bin -> app -> base (declared)'), got)
        self.assertIn(('stale', 'bin-never-reaches-base', 'ghost matches no package'), got)
        self.assertIn(('source', 'production_source_deny', 'bin -> x (path external/x, normal)'), got)
        self.assertEqual({f['message'] for f in found if f['kind'] == 'unzoned'},
                         {'helper (crates/helper) has no zone', 'unused (crates/unused) has no zone'})

    def test_malformed_policy(self):
        bad = {'format': 1, 'boundaries': [{'id': 'x', 'from': ['app'], 'to': ['core'], 'context': 'library',
                                            'graphs': ['declared'], 'direct_allow': 'to'}]}
        found = boundaries.check(self.ws, bad, None, [])
        self.assertEqual([f['message'] for f in found if f['kind'] == 'policy'],
                         ['x: a direct rule must be product context with graphs ["declared"]'])

    def test_analysis_envelope(self):
        cfg = [{'name': 'p', 'policy': self.POLICY, 'enforce': False}]
        r = boundaries.boundaries(self.ws, cfg, {'_config': {'workspace': {'first_party': ['crates', 'services']}}},
                                  lambda s: s)
        self.assertTrue(r['violations'] and not any(v['enforce'] for v in r['violations']))
        self.assertFalse(any('ghost' in v['message'] for v in r['violations']))  # stale names never violate


class GodObjectsTest(Fixture):
    def test_threshold(self):
        r = god_objects.god_objects(self.ws, {'max_methods': 2, 'enforce': True}, {})
        self.assertEqual(r['details']['types'][0]['type'], 'core::Engine')
        self.assertEqual(r['violations'], [{'rule': 'max_methods', 'message': 'core::Engine: 3 > 2', 'enforce': True}])


class ModuleRulesTest(Fixture):
    def test_modgraph_rule(self):
        with tempfile.TemporaryDirectory() as d:
            meta = os.path.join(d, 'meta.json'); rules = os.path.join(d, 'rules.json')
            Path(meta).write_text(json.dumps(self.meta))
            Path(rules).write_text(json.dumps([{'id': 'app-not-engine', 'from': ['app'], 'to': ['core::engine'],
                                                'enforce': False}]))
            text, data = cli.run_detector('modgraph', [meta, '--rules', rules], os.path.join(d, 'out.json'))
        r = cli.summarize('modgraph', data, text, json.loads('[{"id": "app-not-engine", "enforce": false}]'))
        self.assertEqual(r['summary']['rule_violations'], {'app-not-engine': 1})
        self.assertEqual(r['violations'][0]['message'].split(' refs')[0], 'app -> core::engine')
        self.assertFalse(r['violations'][0]['enforce'])


class SurfaceTest(unittest.TestCase):
    """modgraph's surface: what outside code names through a top-level pub module, and pub items nothing names."""

    def test_namespace_and_never_named(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            files = {'codec/src/lib.rs': 'pub mod wire {\n    pub fn encode() {}\n}\npub fn root() {}\npub fn spare() {}\n',
                     'user/src/main.rs': 'fn main() { codec::wire::encode(); codec::root(); }\n'}
            for path, text in files.items():
                (root / path).parent.mkdir(parents=True); (root / path).write_text(text)
            pkgs = [{'id': 'codec', 'name': 'codec', 'manifest_path': str(root / 'codec/Cargo.toml'),
                     'targets': [{'kind': ['lib'], 'name': 'codec', 'src_path': str(root / 'codec/src/lib.rs')}],
                     'dependencies': []},
                    {'id': 'user', 'name': 'user', 'manifest_path': str(root / 'user/Cargo.toml'),
                     'targets': [{'kind': ['bin'], 'name': 'user', 'src_path': str(root / 'user/src/main.rs')}],
                     'dependencies': [{'name': 'codec', 'kind': None, 'rename': None, 'optional': False,
                                       'path': str(root / 'codec')}]}]
            meta = root / 'meta.json'
            meta.write_text(json.dumps({'workspace_root': str(root), 'workspace_members': ['codec', 'user'], 'packages': pkgs}))
            _, data = cli.run_detector('modgraph', [str(meta), '--api-root', 'codec'], str(root / 'out.json'))
        s = data['surface']['codec']
        self.assertEqual(s['named_outside_not_at_root'], ['codec::wire::encode'])
        self.assertEqual(s['named_outside_in_namespace'], {'codec::wire::encode': 'codec::wire'})
        self.assertEqual(s['pub_items_never_named_outside'], ['codec::spare'])


@unittest.skipUnless(shutil.which('cargo') and shutil.which('git'), 'needs git and cargo (metadata only)')
class CliTest(unittest.TestCase):
    """The whole tool on a throwaway repository: run, check's exit status, endgame and diff."""

    def test_end_to_end(self):
        with tempfile.TemporaryDirectory() as d:
            repo = Path(d) / 'repo'; repo.mkdir()
            write_workspace(repo)
            cfg = {'format': 1, 'workspace': {'first_party': ['crates', 'services']},
                   'boundaries': [{'name': 'p', 'policy': 'tree:policy.json'}],
                   'liveness': {'runs': [{'name': 'bins', 'api_roots': []}]},
                   'endgame': {'targets': [{'crate': c, 'job': c} for c in ('app', 'core', 'base', 'bin')],
                               'rules': [{'id': 'E', 'name': 'policy holds', 'kind': 'boundaries', 'policy': 'p'}]}}
            (repo / 'crate-graph.json').write_text(json.dumps(cfg))
            clean = {'format': 1, 'boundaries': []}
            (repo / 'policy.json').write_text(json.dumps(clean))
            git = lambda *a: subprocess.run(['git', '-C', str(repo), *a], check=True, capture_output=True)
            git('init', '-q'); git('add', '.')
            git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', 'one')
            strict = dict(clean, boundaries=[BoundariesTest.POLICY['boundaries'][0]], zones=BoundariesTest.POLICY['zones'])
            (repo / 'policy.json').write_text(json.dumps(strict))
            git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qam', 'two')

            def cg(*args):
                out = io.StringIO()
                with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
                    code = cli.main(['-C', str(repo), *args])
                return code, out.getvalue()
            out = Path(d) / 'out'
            self.assertEqual(cg('check', '-r', 'HEAD~1', '-o', str(out / 'a'))[0], 0)
            code, text = cg('check', '-o', str(out / 'b'))
            self.assertEqual(code, 1)
            self.assertIn('FAIL boundaries p/low-only-low: core -> app (dev)', text)
            self.assertEqual(cg('run', '-o', str(out / 'b'))[0], 0)
            report = json.loads((out / 'b' / 'report.json').read_text())
            self.assertEqual(set(report['analyses']), set(cli.ORDER) - {'modgraph', 'deadmods', 'deaditems'}
                             | {'modgraph-bins', 'deadmods-bins', 'deaditems-bins'})
            for name in report['analyses']:
                env = json.loads((out / 'b' / f'{name}.json').read_text())
                self.assertEqual(set(env), {'analysis', 'revision', 'summary', 'violations', 'details'})
            self.assertFalse((out / 'b' / 'tree').exists())
            code, text = cg('endgame', '--enforce', '-o', str(out / 'c'))
            self.assertEqual(code, 1)
            self.assertIn('ENDGAME SCORECARD', text)
            code, text = cg('diff', 'HEAD~1', 'HEAD', '-o', str(out / 'd'))
            self.assertEqual(code, 0)
            self.assertIn('+ boundaries p/low-only-low: core -> app (dev)', text)


if __name__ == '__main__':
    unittest.main()
