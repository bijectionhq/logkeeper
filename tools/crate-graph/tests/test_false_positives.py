"""Fixtures for false positives a run on a real workspace found (v0.2.0). Each test builds the smallest workspace that
reproduced the finding and checks the tool no longer reports it."""
import contextlib, io, json, os, shutil, subprocess, tempfile, unittest
from pathlib import Path

from crate_graph import cli, config, crates
from crate_graph.workspace import Workspace


def workspace(root, sources, packages):
    """Write `sources` under `root` and return hand-built `cargo metadata` for `packages`:
    {name: {'dir', 'targets': [(kind, name, path)], 'deps': [{'name', 'kind', 'rename', 'features'}]}}."""
    for path, text in sources.items():
        p = root / path; p.parent.mkdir(parents=True, exist_ok=True); p.write_text(text)
    pkgs = []
    for n, spec in packages.items():
        d = root / spec['dir']; d.mkdir(parents=True, exist_ok=True)
        (d / 'Cargo.toml').write_text(f'[package]\nname = "{n}"\n')
        pkgs.append({'id': n, 'name': n, 'manifest_path': str(d / 'Cargo.toml'),
                     'targets': [{'kind': [k], 'name': t, 'src_path': str(d / p)} for k, t, p in spec['targets']],
                     'dependencies': [{'kind': None, 'rename': None, 'optional': False, 'features': [], **dep,
                                       'path': str(root / packages[dep['name']]['dir'])} for dep in spec.get('deps', [])]})
    return {'workspace_root': str(root), 'workspace_members': list(packages), 'packages': pkgs}


LIB = lambda n: [('lib', n, 'src/lib.rs')]


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def edges(self, sources, packages):
        self.meta = workspace(self.root, sources, packages)
        return crates.edges(Workspace(self.meta), {}, {})

    def detector(self, name, *args):
        path = self.root / 'meta.json'; path.write_text(json.dumps(self.meta))
        return cli.run_detector(name, [str(path), *args], str(self.root / 'out.json'))[1]


class EdgesTest(Base):
    def test_production_use_after_a_cfg_test_module_declaration(self):
        # A service binary declares `#[cfg(test)] mod tests;` above its production code, and a second binary
        # lives outside src/. Both use their dependencies in production.
        r = self.edges({
            'crates/authn/src/lib.rs': 'pub fn issue() {}\n',
            'crates/objects/src/lib.rs': 'pub fn put() {}\n',
            'services/cell/src/main.rs': 'mod tenant;\nfn main() { tenant::run(); }\n',
            'services/cell/src/tenant.rs': 'pub mod keys;\n#[cfg(test)]\nmod tests;\n\npub fn run() { authn::issue(); }\n',
            'services/cell/src/tenant/keys.rs': '',
            'services/cell/src/tenant/tests.rs': 'fn t() { authn::issue(); }\n',
            'services/cell/tools/upload.rs': 'fn main() { objects::put(); }\n',
        }, {'authn': {'dir': 'crates/authn', 'targets': LIB('authn')},
            'objects': {'dir': 'crates/objects', 'targets': LIB('objects')},
            'cell': {'dir': 'services/cell', 'targets': [('bin', 'cell', 'src/main.rs'), ('bin', 'upload', 'tools/upload.rs')],
                     'deps': [{'name': 'authn'}, {'name': 'objects'}]}})
        e = r['details']['edges']
        self.assertEqual((e['cell->authn:normal']['prod_refs'], e['cell->authn:normal']['test_refs']), (1, 1))
        self.assertEqual(e['cell->objects:normal']['prod_refs'], 1)
        self.assertEqual((r['summary']['test_only'], r['summary']['zero_ref']), (0, 0))

    def test_renamed_dev_dependency_named_with_a_leading_double_colon(self):
        # `port = { package = "guest_port" }` in [dev-dependencies], named only as `::port::` in a test target.
        r = self.edges({
            'crates/guest_port/src/lib.rs': 'pub struct Transport;\n',
            'services/guest/src/main.rs': 'fn main() {}\n',
            'services/guest/tests/engine.rs': 'use ::port::Transport;\n#[test]\nfn t() { let _ = ::port::Transport; }\n',
        }, {'guest_port': {'dir': 'crates/guest_port', 'targets': LIB('guest_port')},
            'guest': {'dir': 'services/guest', 'targets': [('bin', 'guest', 'src/main.rs'), ('test', 'engine', 'tests/engine.rs')],
                      'deps': [{'name': 'guest_port', 'kind': 'dev', 'rename': 'port'}]}})
        e = r['details']['edges']['guest->guest_port:dev']
        self.assertEqual(e['refs'], 2)
        self.assertEqual(dict(e['top']), {'Transport': 2})
        # The module graph resolves `::port::` to the extern crate too.
        mg = self.detector('modgraph')
        self.assertIn(('guest[test engine]', 'guest_port'), {(x['from'], x['to']) for x in mg['edges']})

    def test_dependency_that_only_enables_a_feature(self):
        # assembly's dev-dependency on guest_v8 names nothing; it turns on guest_v8's `testing` feature.
        r = self.edges({
            'crates/guest_v8/src/lib.rs': 'pub fn run() {}\n',
            'crates/codec/src/lib.rs': 'pub fn c() {}\n',
            'crates/assembly/src/lib.rs': 'pub fn wire() {}\n',
        }, {'guest_v8': {'dir': 'crates/guest_v8', 'targets': LIB('guest_v8')},
            'codec': {'dir': 'crates/codec', 'targets': LIB('codec')},
            'assembly': {'dir': 'crates/assembly', 'targets': LIB('assembly'),
                         'deps': [{'name': 'guest_v8', 'kind': 'dev', 'features': ['testing']},
                                  {'name': 'codec', 'features': ['serde']}]}})
        e = r['details']['edges']
        self.assertEqual(e['assembly->guest_v8:dev']['features'], ['testing'])
        self.assertEqual((r['summary']['feature_only'], r['summary']['zero_ref'], r['summary']['zero_ref_dev_build']), (2, 0, 0))
        w = crates.whatif(Workspace(self.meta), {}, {'edges': r})
        self.assertEqual(w['details']['removed'], [])


class DeadModulesTest(Base):
    """deadmods and modgraph (production roots: bin targets) on small workspaces."""

    def dead(self, sources, packages, *args):
        self.meta = workspace(self.root, sources, packages)
        mods = self.detector('deadmods', *args)
        graph = self.detector('modgraph', *args)
        return ({f"{x['crate']}::{x['module']}" for x in mods['dead']},
                {m['id'] for m in graph['modules'] if m['state'] == 'dead'}, mods, graph)

    APP = {'dir': 'services/app', 'targets': [('bin', 'app', 'src/main.rs')]}

    def test_serde_helpers_named_in_string_attributes(self):
        dead, graph_dead, _, _ = self.dead({
            'crates/outbox/src/lib.rs': 'mod helpers;\nmod unused;\n#[derive(serde::Serialize)]\npub struct Task {\n'
                                        '    #[serde(with = "connector_bytes")]\n    pub b: Vec<u8>,\n'
                                        '    #[serde(default = "crate::helpers::zero", serialize_with = "self::helpers::ser")]\n    pub n: u8,\n}\n'
                                        'mod connector_bytes {\n    pub fn serialize() {}\n    pub fn deserialize() {}\n}\n',
            'crates/outbox/src/helpers.rs': 'pub fn zero() -> u8 { 0 }\npub fn ser() {}\n',
            'crates/outbox/src/unused.rs': 'pub fn u() {}\n',
            'services/app/src/main.rs': 'fn main() { let _ = outbox::Task { b: vec![], n: 0 }; }\n',
        }, {'outbox': {'dir': 'crates/outbox', 'targets': LIB('outbox')},
            'app': dict(self.APP, deps=[{'name': 'outbox'}])})
        self.assertEqual(dead, {'outbox::unused'})
        self.assertEqual(graph_dead, {'outbox::unused'})

    def test_module_re_exported_at_the_crate_root(self):
        # `mod semantics; pub use semantics::{Action as SourceAction, Semantics};`: the API names it, the bin uses
        # only the root's own `Object`.
        dead, graph_dead, _, _ = self.dead({
            'crates/meta/src/lib.rs': 'mod semantics;\nmod unused;\npub use semantics::{\n    Action as SourceAction,\n    Semantics,\n};\n'
                                      'pub struct Object { pub semantics: Semantics }\n',
            'crates/meta/src/semantics.rs': 'pub struct Semantics;\npub struct Action;\n',
            'crates/meta/src/unused.rs': 'pub fn u() {}\n',
            'services/app/src/main.rs': 'fn main() { let _ = meta::Object { semantics: todo!() }; }\n',
        }, {'meta': {'dir': 'crates/meta', 'targets': LIB('meta')}, 'app': dict(self.APP, deps=[{'name': 'meta'}])})
        self.assertEqual(dead, {'meta::unused'})
        self.assertEqual(graph_dead, {'meta::unused'})

    def test_local_module_shadows_a_dependency_of_the_same_name(self):
        # compiler declares `pub mod source_metadata;` and depends on the crate source_metadata.
        dead, graph_dead, _, _ = self.dead({
            'crates/source_metadata/src/lib.rs': 'pub struct CapturedSchema;\n',
            'crates/compiler/src/lib.rs': 'pub mod source_metadata;\nmod unused;\n'
                                          'pub struct Check { pub r: source_metadata::Requirement, pub c: ::source_metadata::CapturedSchema }\n',
            'crates/compiler/src/source_metadata.rs': 'use ::source_metadata::CapturedSchema;\npub struct Requirement(pub CapturedSchema);\n',
            'crates/compiler/src/unused.rs': 'pub fn u() {}\n',
            'services/app/src/main.rs': 'fn main() { let _ = compiler::Check { r: todo!(), c: todo!() }; }\n',
        }, {'source_metadata': {'dir': 'crates/source_metadata', 'targets': LIB('source_metadata')},
            'compiler': {'dir': 'crates/compiler', 'targets': LIB('compiler'), 'deps': [{'name': 'source_metadata'}]},
            'app': dict(self.APP, deps=[{'name': 'compiler'}])})
        self.assertEqual(dead, {'compiler::unused'})
        self.assertEqual(graph_dead, {'compiler::unused'})

    def test_reference_roots(self):
        # Modules a proof area, an ownership table or a generator's inputs name by path; nothing in Rust names them.
        sources = {
            'crates/kernel/src/lib.rs': 'mod disclosure_census;\nmod held;\nmod carriers;\nmod carriers_spec;\nmod unused;\npub fn run() {}\n',
            'crates/kernel/src/disclosure_census.rs': 'pub fn bytes_lt() {}\npub fn spare() {}\n',
            'crates/kernel/src/held.rs': 'pub fn standing() {}\n',
            'crates/kernel/src/carriers.rs': 'pub use crate::carriers_spec::PROFILE;\n',
            'crates/kernel/src/carriers_spec.rs': 'pub const PROFILE: &str = "";\n',
            'crates/kernel/src/carriers.json': '{}\n',
            'crates/kernel/src/unused.rs': 'pub fn u() {}\n',
            'crates/kernel/src/claims/step.rs': 'pub fn step() {}\n',
            'services/app/src/main.rs': 'fn main() { kernel::run(); }\n',
            'verification/verus/area/digests.md': '| `crates/kernel/src/disclosure_census.rs::bytes_lt` | sha256 |\n'
                                                  'binds kernel::held::standing.\n',
            'verification/inventory/ownership.tsv': 'crates/kernel/src/claims/step.rs\tkeep\n',
            'tools/gen/inputs.json': '["crates/kernel/src/carriers.json"]\n',
        }
        packages = {'kernel': {'dir': 'crates/kernel', 'targets': LIB('kernel')}, 'app': dict(self.APP, deps=[{'name': 'kernel'}])}
        refs = [x for g in ('verification/', '**/ownership.tsv', 'tools/gen/inputs.json') for x in ('--reference-root', g)]
        dead, graph_dead, _, _ = self.dead(sources, packages)
        want = {'kernel::' + m for m in ('disclosure_census', 'held', 'carriers', 'carriers_spec', 'unused')}
        self.assertEqual((dead, graph_dead), (want, want))
        dead, graph_dead, mods, graph = self.dead(sources, packages, *refs)
        self.assertEqual((dead, graph_dead), ({'kernel::unused'}, {'kernel::unused'}))
        want_ref = {'disclosure_census', 'held', 'carriers', 'carriers_spec'}
        self.assertEqual({x['module'] for x in mods['referenced']}, want_ref)
        self.assertEqual([os.path.relpath(f, self.root) for f in mods['referenced_orphans']], ['crates/kernel/src/claims/step.rs'])
        self.assertEqual(mods['orphans'], [])
        self.assertEqual({m['id'] for m in graph['modules'] if m['state'] == 'referenced'}, want - {'kernel::unused'})
        self.assertEqual(mods['blanket_reference_files'], [])
        # A table that lists every file (an ownership inventory) would keep everything alive: it is flagged.
        (self.root / 'verification/inventory/ownership.tsv').write_text(
            ''.join(f'{p}\tlane\n' for p in sources if p.startswith('crates/') and p.endswith('.rs')))
        mods = self.detector('deadmods', *refs)
        self.assertEqual([b['file'] for b in mods['blanket_reference_files']], ['verification/inventory/ownership.tsv'])
        self.assertEqual({x['module'] for x in mods['referenced']}, want_ref | {'unused'})
        # `!glob` drops it again.
        mods = self.detector('deadmods', *refs, '--reference-root', '!**/ownership.tsv')
        self.assertEqual(({x['module'] for x in mods['referenced']}, mods['blanket_reference_files']), (want_ref, []))
        self.assertEqual([os.path.basename(f) for f in mods['orphans']], ['step.rs'])
        items = self.detector('deaditems', *refs)
        # Item level: a module's path keeps no item alive; `file.rs::item` and `crate::...::item` do.
        self.assertEqual({x['item'] for x in items['referenced']}, {'bytes_lt', 'standing'})
        self.assertEqual({x['item'] for x in items['dead']}, {'spare', 'u', 'PROFILE'})

    def test_module_graph_edges_that_name_nothing(self):
        # `pub(in crate::a)` restricts visibility and uses nothing; `use super::*` is an edge only for names used.
        self.meta = workspace(self.root, {
            'crates/w/src/lib.rs': 'mod a;\nmod b;\npub fn run() { a::go(); b::used_glob::y(); b::unused_glob::z(); }\n',
            'crates/w/src/a.rs': 'mod inner;\npub fn go() { inner::h(); }\n',
            'crates/w/src/a/inner.rs': 'pub(in crate::a) fn h() {}\n',
            'crates/w/src/b.rs': 'use std::collections::HashMap;\npub struct Thing;\nfn mk() -> Thing { Thing }\n'
                                 'pub mod used_glob;\npub mod unused_glob;\n',
            'crates/w/src/b/used_glob.rs': 'use super::*;\npub fn y() -> Thing { let _m: HashMap<u8, u8> = HashMap::new(); mk() }\n',
            'crates/w/src/b/unused_glob.rs': 'use super::*;\npub fn z() -> u8 { 0 }\n',
            'services/app/src/main.rs': 'fn main() { w::run(); }\n',
        }, {'w': {'dir': 'crates/w', 'targets': LIB('w')}, 'app': dict(self.APP, deps=[{'name': 'w'}])})
        edges = {(x['from'], x['to']): x for x in self.detector('modgraph')['edges']}
        self.assertNotIn(('w::a::inner', 'w::a'), edges)
        self.assertNotIn(('w::b::unused_glob', 'w::b'), edges)
        self.assertEqual(edges[('w::b::used_glob', 'w::b')]['items'], {'Thing': 1, 'mk': 1})


class ReferenceRootsConfigTest(unittest.TestCase):
    def test_reference_roots_are_relative_globs(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / 'crate-graph.json'
            p.write_text(json.dumps({'format': 1, 'liveness': {'reference_roots': ['verification/', '**/ownership.tsv']}}))
            self.assertEqual(config.load(str(p))['liveness']['reference_roots'], ['verification/', '**/ownership.tsv'])
            for bad in ('verification', ['/abs/path'], ['!/abs'], ['!'], [3]):
                p.write_text(json.dumps({'format': 1, 'liveness': {'reference_roots': bad}}))
                with self.assertRaises(config.ConfigError):
                    config.load(str(p))


class IsolationTest(Base):
    """Outputs are keyed by the analysed checkout only: nothing from one run reaches another in the same process
    or the same output directory."""

    A = {'crates/lk/src/lib.rs': 'mod wal;\npub fn run() {}\n', 'crates/lk/src/wal.rs': 'pub fn logkeeper_only() {}\n',
         'services/app/src/main.rs': 'fn main() { lk::run(); }\n'}
    B = {'crates/lk/src/lib.rs': 'pub fn run() {}\npub fn bijection_dead() {}\n', 'crates/lk/src/wal.rs': '',
         'services/app/src/main.rs': 'fn main() { lk::run(); }\n',
         'tools/keep/src/main.rs': 'fn main() { lk::bijection_dead(); }\n'}
    PKGS = {'lk': {'dir': 'crates/lk', 'targets': LIB('lk')},
            'app': {'dir': 'services/app', 'targets': [('bin', 'app', 'src/main.rs')], 'deps': [{'name': 'lk'}]}}

    def test_detectors_rerun_in_one_process(self):
        # Checkout A, then checkout B at the same paths: B's run must not see A's files, proof dir or ignored dirs.
        self.meta = workspace(self.root, self.A, self.PKGS)
        first = {n: self.detector(n, '--ignore-dir', 'tools', '--proof-dir', 'proofs') for n in ('modgraph', 'deadmods', 'deaditems')}
        self.assertIn('lk::wal', {m['id'] for m in first['modgraph']['modules']})
        shutil.rmtree(self.root / 'crates')
        self.meta = workspace(self.root, self.B, self.PKGS)
        graph, mods, items = (self.detector(n) for n in ('modgraph', 'deadmods', 'deaditems'))
        self.assertEqual({m['id'] for m in graph['modules']}, {'lk'})
        self.assertEqual(mods['dead'], [])
        everything = json.dumps([graph, mods, items])
        self.assertNotIn('logkeeper_only', everything)
        self.assertEqual([os.path.basename(f) for f in mods['orphans']], ['wal.rs'])  # B declares no `mod wal`
        # tools/ was ignored only for A's run: B's tools/keep still uses bijection_dead.
        self.assertEqual(items['dead'], [])

    def test_detector_paths_outside_the_checkout_are_refused(self):
        self.assertEqual(list(cli.foreign_paths({'a': ['/elsewhere/x.rs:3', str(self.root / 'y.rs')]}, os.path.realpath(self.root))),
                         ['/elsewhere/x.rs:3'])

    @unittest.skipUnless(shutil.which('cargo') and shutil.which('git'), 'needs git and cargo (metadata only)')
    def test_output_directory_holds_one_checkout(self):
        out = self.root / 'out'
        repos = []
        for name, sources in (('a', self.A), ('b', self.B)):
            repo = self.root / name
            workspace(repo, sources, self.PKGS)
            (repo / 'Cargo.toml').write_text('[workspace]\nresolver = "2"\nmembers = ["crates/lk", "services/app"]\n')
            for d in ('crates/lk', 'services/app'):
                deps = '[dependencies]\nlk = { path = "../../crates/lk" }\n' if d == 'services/app' else ''
                (repo / d / 'Cargo.toml').write_text(f'[package]\nname = "{d.split("/")[1]}"\nversion = "0.0.0"\nedition = "2021"\n{deps}')
            (repo / 'crate-graph.json').write_text('{"format": 1}')
            git = lambda *a: subprocess.run(['git', '-C', str(repo), *a], check=True, capture_output=True)
            git('init', '-q'); git('add', '.'); git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', name)
            repos.append(repo)
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(cli.main(['run', '-C', str(repos[0]), '-o', str(out)]), 0)
            self.assertTrue((out / 'deaditems-bins.json').exists())
            self.assertEqual(cli.main(['run', '-C', str(repos[1]), '-o', str(out), '--only', 'crates']), 0)
        report = json.loads((out / 'report.json').read_text())
        self.assertEqual(report['checkout'], subprocess.run(['git', '-C', str(repos[1]), 'rev-parse', '--show-toplevel'],
                                                            capture_output=True, text=True).stdout.strip())
        self.assertEqual(sorted(p.name for p in out.iterdir()), ['crates.json', 'crates.txt', 'metadata.json', 'report.json'])


if __name__ == '__main__':
    unittest.main()
