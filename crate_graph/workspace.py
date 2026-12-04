"""A revision's tree, its `cargo metadata`, and the workspace graph read from them. Compiles nothing."""
import functools, glob, os, re, shutil, subprocess, tarfile

LIB_KINDS = {'lib', 'rlib', 'proc-macro', 'cdylib', 'staticlib', 'dylib'}
PRODUCTION_KINDS = LIB_KINDS | {'bin', 'custom-build'}
TEST_FILE = re.compile(r'(^|/)(tests?|testing|test_\w+|\w+_tests?)(\.rs|/)')
CFG_TEST_MOD = re.compile(r'#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]\s*(?:#\s*\[[^\]]*\]\s*)*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+(\w+)\s*;')
KINDS = ('normal', 'dev', 'build')
SECTION = {'normal': 'dependencies', 'dev': 'dev-dependencies', 'build': 'build-dependencies'}


def git(repo, *args):
    return subprocess.run(['git', '-C', repo, *args], capture_output=True, text=True, check=True).stdout.strip()


def export(repo, sha, dest):
    """Write the tree of commit `sha` to `dest` with `git archive`; the working tree is never read."""
    shutil.rmtree(dest, ignore_errors=True)
    os.makedirs(dest)
    proc = subprocess.Popen(['git', '-C', repo, 'archive', '--format=tar', sha], stdout=subprocess.PIPE)
    def safe(member, path):  # drop a link that leaves the tree instead of failing the export
        try:
            return tarfile.data_filter(member, path)
        except tarfile.FilterError:
            return None
    with tarfile.open(fileobj=proc.stdout, mode='r|') as tar:
        tar.extractall(dest, filter=safe)
    if proc.wait():
        raise RuntimeError(f'git archive {sha} failed')


def cargo_metadata(tree, manifest='Cargo.toml'):
    """`cargo metadata --no-deps --offline`: reads manifests only, resolves and downloads nothing."""
    env = dict(os.environ, RUSTUP_AUTO_INSTALL='0', CARGO_NET_OFFLINE='true')
    out = subprocess.run(['cargo', 'metadata', '--no-deps', '--offline', '--format-version', '1',
                          '--manifest-path', os.path.join(tree, manifest)],
                         cwd=tree, env=env, capture_output=True, text=True)
    if out.returncode:
        raise RuntimeError('cargo metadata failed:\n' + out.stderr)
    return out.stdout


def under(path, dirs):
    return any(path == d or path.startswith(d.rstrip('/') + '/') for d in dirs)


class Workspace:
    """Workspace members by package name. `first_party` are the graph's nodes (all members by default)."""

    def __init__(self, meta, first_party_dirs=None, ignore_dirs=()):
        self.meta, self.root = meta, meta['workspace_root']
        by_id = {p['id']: p for p in meta['packages']}
        self.packages = {by_id[i]['name']: by_id[i] for i in meta['workspace_members']}
        self.dir = {n: os.path.relpath(os.path.dirname(p['manifest_path']), self.root) for n, p in self.packages.items()}
        self.first_party = sorted(n for n, d in self.dir.items()
                                  if (first_party_dirs is None or under(d, first_party_dirs)) and not under(d, ignore_dirs))
        self.lib = {}
        for n, p in self.packages.items():
            lib = next((t for t in p['targets'] if set(t['kind']) & LIB_KINDS), None)
            self.lib[n] = lib['name'].replace('-', '_') if lib else None
        # deps[n][kind][target] for targets that are workspace members; target-specific deps fold into their kind
        self.deps = {n: {k: {} for k in KINDS} for n in self.packages}
        for n, p in self.packages.items():
            for d in p['dependencies']:
                if d['name'] in self.packages:
                    self.deps[n][d['kind'] or 'normal'][d['name']] = {
                        'alias': (d.get('rename') or d['name']).replace('-', '_'),
                        'optional': d.get('optional', False), 'target': d.get('target'), 'path': d.get('path'),
                        'features': sorted(d.get('features') or [])}

    def graph(self, kinds=('normal',), nodes=None):
        nodes = set(self.first_party if nodes is None else nodes)
        return {n: {t for k in kinds for t in self.deps[n][k] if t in nodes} - {n} for n in sorted(nodes)}

    def aliases(self, src, dst):
        """The names `src` can write `dst`'s paths under: its import alias and `dst`'s lib name."""
        names = {d['alias'] for k in KINDS for t, d in self.deps[src][k].items() if t == dst}
        return sorted(names | ({self.lib[dst]} if self.lib[dst] else set()))

    @functools.cache
    def target_files(self, n):
        """Every Rust file of package `n`, by role: {path: 'prod' | 'test'}. Production files are the module trees of
        its lib, bin and build-script targets (wherever `cargo metadata` puts them) plus anything under `src/`; test
        files are the trees of its test, bench and example targets, files named like tests, and files a production
        file declares with `#[cfg(test)] mod x;`. A file reached both ways is production."""
        from .deadmods import collect_tree, strip
        d = os.path.join(self.root, self.dir[n])
        prod, test, roots = set(), set(), set()
        for t in self.packages[n]['targets']:
            reached = set()
            collect_tree(os.path.normpath(t['src_path']), reached, set(), owns_dir=True)
            roots.add(os.path.normpath(t['src_path']))
            (prod if set(t['kind']) & PRODUCTION_KINDS else test).update(reached)
        prod |= {os.path.normpath(f) for f in glob.glob(f'{d}/src/**/*.rs', recursive=True) + glob.glob(f'{d}/build.rs')}
        gated = set()
        for f in sorted(prod):
            for m in CFG_TEST_MOD.finditer(strip(self.text(f))):
                stem = os.path.splitext(os.path.basename(f))[0]
                base = os.path.dirname(f) if f in roots or stem in ('lib', 'main', 'mod') else os.path.join(os.path.dirname(f), stem)
                for c in (os.path.join(base, m.group(1) + '.rs'), os.path.join(base, m.group(1), 'mod.rs')):
                    if os.path.isfile(c):
                        collect_tree(c, gated, set()); break
        out = {}
        for f in prod | test:
            rel = os.path.relpath(f, d)
            is_test = f not in prod or f in gated or bool(TEST_FILE.search(rel[4:] if rel.startswith('src/') else rel))
            out[f] = 'test' if is_test else 'prod'
        return dict(sorted(out.items()))

    @functools.cache
    def files(self, n):
        """Production files (module trees of lib, bin and build-script targets, and `src/`): sizes and reach."""
        d = os.path.join(self.root, self.dir[n])
        under_src = {f for f in self.target_files(n) if f.startswith(d + '/src/')}
        return sorted(f for f, role in self.target_files(n).items() if role == 'prod' or f in under_src)

    @functools.cache
    def text(self, path):
        with open(path, errors='ignore') as f:
            return f.read()

    def source(self, n):
        """The text of every file of every target: production and test code, for reference counts."""
        return '\n'.join(self.text(f) for f in self.target_files(n))

    def loc(self, n):
        return sum(self.text(f).count('\n') for f in self.files(n))

    def src_bytes(self, n):
        return sum(os.path.getsize(f) for f in self.files(n))


# Graph helpers over {node: set(successors)}.

def depths(g):
    """Longest path (in edges) from each node; nodes on a cycle count the cycle once."""
    memo, onstack = {}, set()

    def d(n):
        if n in memo: return memo[n]
        if n in onstack: return 0
        onstack.add(n)
        v = max((1 + d(m) for m in g[n]), default=0)
        onstack.discard(n); memo[n] = v
        return v
    for n in g: d(n)
    return memo


def closure(g, n):
    seen, stack = set(), list(g[n])
    while stack:
        m = stack.pop()
        if m not in seen:
            seen.add(m); stack.extend(g[m])
    seen.discard(n)
    return seen


def reverse(g):
    r = {n: set() for n in g}
    for n, ms in g.items():
        for m in ms: r[m].add(n)
    return r


def sccs(g):
    """Strongly connected components with more than one node (iterative Tarjan)."""
    index, low, onstack, stack, out, counter = {}, {}, set(), [], [], [0]
    for root in g:
        if root in index: continue
        work = [(root, iter(sorted(g[root])))]
        index[root] = low[root] = counter[0]; counter[0] += 1; stack.append(root); onstack.add(root)
        while work:
            v, it = work[-1]
            w = next(it, None)
            if w is not None:
                if w not in index:
                    index[w] = low[w] = counter[0]; counter[0] += 1; stack.append(w); onstack.add(w)
                    work.append((w, iter(sorted(g[w]))))
                elif w in onstack:
                    low[v] = min(low[v], index[w])
                continue
            work.pop()
            if work: low[work[-1][0]] = min(low[work[-1][0]], low[v])
            if low[v] == index[v]:
                comp = []
                while True:
                    w = stack.pop(); onstack.discard(w); comp.append(w)
                    if w == v: break
                if len(comp) > 1: out.append(sorted(comp))
    return sorted(out)


def chain(g, n, depth):
    """Follow the deepest successor from `n` (ties broken by name): one longest path."""
    path, seen = [n], {n}
    while True:
        nxt = [m for m in sorted(g[path[-1]]) if m not in seen]
        if not nxt: return path
        m = max(nxt, key=lambda x: depth[x])
        path.append(m); seen.add(m)
