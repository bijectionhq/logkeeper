"""Fixture tests for deadmods and deaditems (ported from the study's test_deadmods.py and test_deaditems.py)."""
import contextlib, hashlib, io, json, os, tempfile, unittest
from pathlib import Path

from crate_graph import deaditems, deadmods

F = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'fixtures', 'deadmods')


def pkg(n, targets, deps):
    return {'id': n, 'name': n, 'manifest_path': f'{F}/crates/{n}/Cargo.toml', 'targets': targets,
            'dependencies': [{'name': d, 'kind': None, 'rename': None} for d in deps]}


def meta(alpha_tests):
    tests = [{'kind': ['test'], 'name': t, 'src_path': f'{F}/crates/alpha/tests/{t}.rs'} for t in alpha_tests]
    return {'workspace_root': F, 'workspace_members': ['alpha', 'beta'], 'packages': [
        pkg('alpha', [{'kind': ['lib'], 'name': 'alpha', 'src_path': f'{F}/crates/alpha/src/lib.rs'}] + tests, []),
        pkg('beta', [{'kind': ['bin'], 'name': 'beta', 'src_path': f'{F}/crates/beta/src/main.rs'}], ['alpha'])]}


def run(tool, tmp, m, *args):
    (tmp / 'meta.json').write_text(json.dumps(m))
    report = tmp / 'report.json'
    with contextlib.redirect_stdout(io.StringIO()):
        tool.main([str(tmp / 'meta.json'), '--json', str(report), *args])
    return json.loads(report.read_text())


def binding(relative, item, role, line=1, name=None):
    return {'status': 'source-resolved', 'id': 'fixture.' + (name or item), 'revision': 1, 'role': role,
            'file': relative, 'line': line, 'file_sha256': hashlib.sha256((Path(F) / relative).read_bytes()).hexdigest(),
            'locator': {'item': item}, 'consumers': {'areas': ['v']}}


class DeadModsTest(unittest.TestCase):
    def test_fixture(self):
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            default = run(deadmods, tmp, meta(['it']))
            (tmp / 'bindings.json').write_text(json.dumps([
                binding('crates/alpha/src/pathref.rs', 'alpha::pathref::p', 'verified'),
                binding('crates/alpha/src/proofonly.rs', 'alpha::proofonly::po', 'reviewed')]))
            indexed = run(deadmods, tmp, meta(['it']), '--proof-bindings', str(tmp / 'bindings.json'))
        mods = lambda r, s: {x['module'] for x in r[s] if x['crate'] == 'alpha'}
        # A path import and an executable include remain diagnostics without a binding.
        # A resolved verified binding supplies proof reach, and a reviewed one stays review-only.
        want_dead = {'dead', 'chain_b', 'impls_dead', 'strings', 'dead_inline', 'pathref', 'proofonly'}
        self.assertEqual(mods(default, 'dead'), want_dead)
        self.assertEqual(mods(default, 'test_only'), {'testonly'})
        self.assertFalse(mods(default, 'proof_only'))
        self.assertEqual({Path(e['target']).stem for e in default['legacy_proof_includes']}, {'pathref', 'proofonly'})
        self.assertEqual(mods(indexed, 'dead'), want_dead - {'pathref'})
        self.assertEqual(mods(indexed, 'test_only'), {'testonly'})
        self.assertEqual(mods(indexed, 'proof_only'), {'pathref'})
        self.assertEqual(indexed['orphans'], default['orphans'])
        orphans = '\n'.join(default['orphans'])
        self.assertIn('orphan.rs', orphans)
        for x in ('kid.rs', 'odd_name', 'unusedkid', 'leaf.rs', 'pchild.rs', 'sub/mod.rs'):
            self.assertNotIn(x, orphans)


class DeadItemsTest(unittest.TestCase):
    def test_fixture(self):
        relative = 'crates/alpha/src/items.rs'
        body = (Path(F) / relative).read_bytes()
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            default = run(deaditems, tmp, meta(['it', 'it2']), '--crate', 'alpha')
            line = body[:body.index(b'pub fn json_proved')].count(b'\n') + 1
            (tmp / 'bindings.json').write_text(json.dumps([
                binding(relative, 'alpha::items::json_proved', 'verified', line, 'json-proved')]))
            indexed = run(deaditems, tmp, meta(['it', 'it2']), '--crate', 'alpha', '--proof-bindings', str(tmp / 'bindings.json'))
        items = lambda r, s: {x['item'] for x in r[s] if x['at'].startswith(relative + ':')}
        # A legacy Rust path and an arbitrary JSON function field do not bind a definition. A resolver row
        # supplies proof reach only. Format and attribute uses still supply production reach.
        want = {'dead_fn', 'only_dead_caller', 'OnlyImpl', 'reexported_unused', 'in_string_only',
                'dead_macro', 'PROOF_USED', 'json_proved'}  # toplevel_macro stays live
        self.assertEqual(items(default, 'dead'), want)
        self.assertEqual(items(default, 'test_only'), {'test_used'})
        self.assertFalse(items(default, 'proof_only'))
        self.assertEqual(items(indexed, 'dead'), want - {'json_proved'})
        self.assertEqual(items(indexed, 'test_only'), {'test_used'})
        self.assertEqual(items(indexed, 'proof_only'), {'json_proved'})


if __name__ == '__main__':
    unittest.main()
