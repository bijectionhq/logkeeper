#!/usr/bin/env python3
"""modgraph: the module-level graph of a Cargo workspace, from source only (no compilation).

usage: crate-graph tool modgraph <cargo-metadata.json> [--json out.json] [--rules rules.json] [--top N]
                   [--ignore-dir DIR ...] [--proof-dir DIR] [--api-root PKG ...] [--reference-root GLOB ...]

With few crates, the crate graph says little; the module graph says what the code depends on. This tool
builds every module at every depth (file-backed and inline), resolves the paths each module names, and
reports:
- HUBS: modules with the most distinct production users, and what each user takes from them;
- USES: for every module, the modules it uses (production), with reference counts and items;
- FAN: fan-in and fan-out per module, own lines, visibility, cfg gates;
- CYCLES: strongly connected components over production use edges (re-exports left out), once with
  every edge and once without edges between a module and its own ancestors (`super::X` from a child
  into its parent's items, or a parent using its child's items);
- SURFACE: per crate, modules reachable as `pub` from the crate root, module-level `pub` items, `pub use`
  re-exports and `pub fn` methods, and how much of that surface anything outside the crate names;
- LIVENESS: modules no production root reaches (dead), reached only from tests, or only from harnesses
  (fuzz targets: a non-member package whose manifest has `[package.metadata] cargo-fuzz = true`), and, with
  --reference-root (see deadmods.py), modules live only because a reference-root file names them (referenced);
- RULES: violations of module-boundary rules (`--rules`), each with the referencing site. A rules file is a
  list of {"id", "why", "from": [pattern], "to": [pattern], "except_from", "except_to", "items": [name],
  "include_tests": bool, "ignore_reexports": bool}. A pattern names a module and its descendants;
  `mod$` names the module alone; `*` names everything. `items` limits the rule to edges naming one of them.

Nodes. A crate's modules come from its lib target. Every other target (bins, tests, examples, benches) and
every non-member package under the workspace root that names a member by path dependency becomes a
consumer node set of its own, named `pkg[kind name]`.

Edges. A path resolves Rust 2018 style from the module that names it: `crate::`, `self::`, `super::`, a
child module, a name the module binds with `use` (followed through re-exports and globs), or a dependency
crate's alias. A path resolves to the deepest module it names; when it then names an item another module
re-exports, the edge goes to the module that defines the item. Edges from `#[cfg(test)]` modules, from
test-file modules (tests.rs, *_tests.rs) and from `#[cfg(test)]` items are test edges. Module-level
`pub use` lines are re-export edges. `impl Type` / `impl Trait for Type` in module B for a type defined in
module A adds a liveness-only edge A -> B (an impl lives when its type lives), never a use edge.
`name!` for a `macro_rules!` defined in another workspace module is a use edge.

Like deadmods.py it reasons by name, not by type: it can miss a use (a method call through a value names
no module) and so can call a module unused when only its values flow through generic code; read DEAD as
"nothing names it", then check.
"""
import bisect, json, os, re, sys, tomllib
from collections import Counter, defaultdict

from . import deadmods
from .deadmods import block_end, corpus_walk, ghost_spans, mask_spans, owning_manifest, proof_source, strip

IDENT = r'[A-Za-z_][A-Za-z0-9_]*'
MODDECL = re.compile(rf'((?:#\s*\[[^\]]*\]\s*)*)(pub(?:\s*\([^)]*\))?\s+)?mod\s+({IDENT})\s*(;|\{{)')
ITEM = re.compile(rf'(?m)^[ \t]*((?:#\s*\[[^\]]*\]\s*)*)(pub(?:\s*\([^)]*\))?\s+)?(?:(?:default|async|const|unsafe|extern\s*(?:""\s*)?)\s+)*'
                  rf'(fn|struct|enum|trait|type|const|static|union|macro_rules!)\s*({IDENT})')
USE = re.compile(r'\b(pub(?:\s*\([^)]*\))?\s+)?use\s+')
PATH = re.compile(rf'(?<![A-Za-z0-9_:$])((?:\$?{IDENT}::)+{IDENT})')
EXTERN_PATH = re.compile(rf'(?<![A-Za-z0-9_:$])::((?:{IDENT}::)*{IDENT})')  # `::dep::x`: an extern crate only
IMPL = re.compile(r'(?m)^[ \t]*(?:unsafe\s+)?impl\b')
MACRO_CALL = re.compile(rf'(?<![A-Za-z0-9_])({IDENT})!')
PUB_IN = re.compile(r'\bpub\s*\(\s*in\s+[^)]*\)')  # `pub(in path)` restricts visibility; it uses nothing
WORD = re.compile(rf'\b{IDENT}\b')
CFG_TEST = re.compile(r'#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]')
LIB_KINDS = {'lib', 'rlib', 'proc-macro', 'cdylib', 'staticlib'}


class File:
    cache = {}

    def __init__(self, path):
        raw = open(path, errors='ignore').read()
        st = strip(raw)
        self.path, self.raw = path, raw
        self.st = mask_spans(st, ghost_spans(st))
        self.nl = [i for i, c in enumerate(self.st) if c == '\n']
        depth, d = [], 0
        for c in self.st:
            depth.append(d)
            if c == '{': d += 1
            elif c == '}': d -= 1
        depth.append(d)
        self.depth = depth
        self.test_spans = []
        for m in CFG_TEST.finditer(self.st):
            i = self.st.find('{', m.end()); semi = self.st.find(';', m.end())
            if i < 0: continue
            if 0 <= semi < i: self.test_spans.append((m.start(), semi + 1))
            else: self.test_spans.append((m.start(), block_end(self.st, i)))

    @classmethod
    def get(cls, path):
        if path not in cls.cache: cls.cache[path] = File(path)
        return cls.cache[path]

    def line(self, pos): return bisect.bisect_right(self.nl, pos - 1) + 1

    def in_test(self, pos): return any(a <= pos < b for a, b in self.test_spans)


class Mod:
    def __init__(self, crate, path, file, region, vis, cfg, test, parent):
        self.crate, self.path, self.file, self.region = crate, path, file, region
        self.vis, self.cfg, self.test, self.parent = vis, cfg, test, parent
        self.children, self.items, self.bindings, self.globs = {}, {}, {}, []
        self.holes = []          # regions of inline children, excluded from this module's text
        self.uses = []           # (segs, pos, kind) kind: use | path | reexport | macro
        self.impls = []          # (segs, pos)
        self.pub_uses = 0
        self.pub_bindings = set()
        self.pub_globs = []      # `pub use path::*` at module level
        self.pub_methods = 0
        self.glob_uses = []      # (segs, pos): `use path::*` that re-exports nothing; an edge only for names used
        self.words = set()       # identifiers in this module's own code, outside `use` declarations

    @property
    def id(self): return '::'.join((self.crate,) + self.path)

    def own(self, pos):
        a, b = self.region
        return a <= pos < b and not any(x <= pos < y for x, y in self.holes)

    def lines(self):
        a, b = self.region
        n = self.file.st.count('\n', a, b) - sum(self.file.st.count('\n', x, y) for x, y in self.holes)
        return max(n, 1)

    def site(self, pos):
        return f'{os.path.relpath(self.file.path, ROOT)}:{self.file.line(pos)}'

    def ancestors(self):
        m, out = self.parent, []
        while m: out.append(m); m = m.parent
        return out

    def public(self):
        """Reachable as `pub` from the crate root: every module on the way is plain `pub`."""
        m = self
        while m.parent:
            if m.vis != 'pub': return False
            m = m.parent
        return True


def is_test_file(path):
    b = os.path.basename(path)
    return b == 'tests.rs' or b.endswith('_tests.rs') or b.startswith('test_')


def expand(tree, prefix=()):
    """A `use` tree -> [(segs, alias)]; alias None keeps the last segment's name, '*' marks a glob."""
    t = ' '.join(tree.split()).strip()
    if t.startswith('::'):  # `use ::dep::x`: '::' as the first segment marks an extern crate
        t = t[2:]
        if not prefix: prefix = ('::',)
    i = t.find('{')
    if i < 0:
        parts = re.split(r'\s+as\s+', t)
        segs = prefix + tuple(x for x in parts[0].replace(' ', '').split('::') if x)
        alias = parts[1].strip() if len(parts) > 1 else None
        if segs and segs[-1] == 'self': segs = segs[:-1]
        if segs and segs[-1] == '*': return [(segs[:-1], '*')]
        return [(segs, alias)] if segs else []
    head = tuple(x for x in t[:i].replace(' ', '').split('::') if x)
    body = t[i + 1:t.rfind('}')]
    parts, depth, cur = [], 0, ''
    for ch in body:
        if ch == '{': depth += 1
        if ch == '}': depth -= 1
        if ch == ',' and depth == 0: parts.append(cur); cur = ''
        else: cur += ch
    parts.append(cur)
    out = []
    for p in parts:
        if p.strip() == 'self': out.append((prefix + head, None))
        elif p.strip(): out.extend(expand(p, prefix + head))
    return out


class Crate:
    def __init__(self, name, pkg, kind, aliases, root_file):
        self.name, self.pkg, self.kind, self.aliases = name, pkg, kind, aliases
        self.mods = []
        self.root = self.build((), File.get(root_file), None, 'pub', [], False, None, owns_dir=True)

    def build(self, path, f, region, vis, cfg, test, parent, owns_dir=False, moddir=None):
        region = region or (0, len(f.st))
        m = Mod(self.name, path, f, region, vis, cfg, test, parent)
        self.mods.append(m)
        a, b = region
        base = f.depth[a]
        if moddir is None:
            stem = os.path.splitext(os.path.basename(f.path))[0]
            moddir = os.path.dirname(f.path) if owns_dir or stem in ('lib', 'main', 'mod') else os.path.join(os.path.dirname(f.path), stem)
        seg = f.st[a:b]
        for d in MODDECL.finditer(seg):
            pos = a + d.start(3)
            if f.depth[pos] != base: continue
            attrs, v, name, tail = d.group(1), (d.group(2) or '').strip(), d.group(3), d.group(4)
            cvis = 'pub' if v == 'pub' else ('restricted' if v else 'private')
            l0 = f.line(a + d.start()); l1 = f.line(a + d.start(3))
            raw_attrs = '\n'.join(f.raw.split('\n')[l0 - 1:l1])
            own = [' '.join(x.split()) for x in re.findall(r'#\s*\[\s*cfg\s*\(((?:[^()]|\((?:[^()]|\([^()]*\))*\))*)\)\s*\]', raw_attrs)]
            ccfg = cfg + own
            ctest = test or any(x == 'test' or (x.startswith('all(') and re.search(r'[(,\s]test\b', x) and 'not(test' not in x.replace(' ', ''))
                                for x in own)
            if tail == '{':
                ob = a + d.end() - 1
                cb = block_end(f.st, ob)
                m.holes.append((ob, cb))
                c = self.build(path + (name,), f, (ob + 1, cb - 1), cvis, ccfg, ctest, m, moddir=os.path.join(moddir, name))
            else:
                pm = re.search(r'path\s*=\s*@@(.+?)@@', attrs)
                cand = ([os.path.normpath(os.path.join(moddir if parent is not None and region != (0, len(f.st)) else os.path.dirname(f.path), pm.group(1).replace('%20', ' ')))]
                        if pm else [os.path.join(moddir, name + '.rs'), os.path.join(moddir, name, 'mod.rs')])
                target = next((x for x in cand if os.path.isfile(x)), None)
                if target is None: continue
                cf = File.get(target)
                c = self.build(path + (name,), cf, None, cvis, ccfg, ctest or is_test_file(target), m, owns_dir=bool(pm))
            m.children[name] = c
        self.scan(m)
        return m

    def scan(self, m):
        f = m.file; st = f.st; a, b = m.region
        base = f.depth[a]
        for it in ITEM.finditer(st, a, b):
            pos = it.start(4)
            if not m.own(pos): continue
            d = f.depth[pos]
            if d == base:
                kind = it.group(3)
                if kind == 'macro_rules!':
                    m.items[it.group(4)] = ('macro', 'export' if 'macro_export' in (it.group(1) or '') else 'local', pos)
                else:
                    m.items[it.group(4)] = (kind, (it.group(2) or '').strip(), pos)
            elif d == base + 1 and it.group(3) == 'fn' and (it.group(2) or '').strip() == 'pub':
                m.pub_methods += 1
        uses = []
        for u in USE.finditer(st, a, b):
            if not m.own(u.start()): continue
            k = u.end(); depth = 0
            while k < b:
                if st[k] == '{': depth += 1
                elif st[k] == '}':
                    if depth == 0: break
                    depth -= 1
                elif st[k] == ';' and depth == 0: break
                k += 1
            uses.append((u.start(), k))
            toplevel = f.depth[u.start()] == base
            vis = (u.group(1) or '').strip()
            for segs, alias in expand(st[u.end():k]):
                if not segs: continue
                kind = 'reexport' if toplevel and vis else 'use'
                if alias == '*' and kind == 'use': m.glob_uses.append((segs, u.start()))
                else: m.uses.append((segs, u.start(), kind))
                if toplevel:
                    if alias == '*': m.globs.append(segs)
                    elif alias != '_': m.bindings[alias or segs[-1]] = segs
                    if vis == 'pub':
                        m.pub_uses += 1
                        if alias not in ('*', '_'): m.pub_bindings.add(alias or segs[-1])
                        if alias == '*': m.pub_globs.append(segs)
        masked = mask_spans(st, uses + [(x.start(), x.end()) for x in PUB_IN.finditer(st, a, b)])
        pieces, cur = [], a
        for x, y in sorted(m.holes):
            pieces.append(masked[cur:x]); cur = y
        pieces.append(masked[cur:b])
        m.words = set(WORD.findall(''.join(pieces)))
        for p in PATH.finditer(masked, a, b):
            if not m.own(p.start()): continue
            segs = tuple(x for x in p.group(1).split('::') if x)
            m.uses.append((segs, p.start(), 'path'))
        for p in EXTERN_PATH.finditer(masked, a, b):
            if not m.own(p.start()): continue
            m.uses.append((('::',) + tuple(p.group(1).split('::')), p.start(), 'path'))
        for c in MACRO_CALL.finditer(masked, a, b):
            if m.own(c.start()): m.uses.append(((c.group(1),), c.start(), 'macro'))
        for im in IMPL.finditer(st, a, b):
            if not m.own(im.start()) or f.depth[im.start()] != base: continue
            brace = st.find('{', im.end())
            if brace < 0: continue
            header = re.split(r'\bwhere\b', st[im.end():brace])[0]
            header = re.sub(r'^\s*<(?:[^<>]|<(?:[^<>]|<[^<>]*>)*>)*>', '', header)
            if re.search(r'\bfor\b', header): header = re.split(r'\bfor\b', header, maxsplit=1)[1]
            ty = re.sub(r'<.*', '', header, flags=re.S).strip().lstrip('&').strip()
            segs = tuple(x for x in ty.split('::') if x)
            if segs and all(re.fullmatch(IDENT, s) for s in segs): m.impls.append((segs, im.start()))


def resolve(m, segs, crates, depth=0, strict=False, via=None):
    """(target module, item name or None), or None when the path leaves the workspace.
    strict: the last name must be found (used when trying glob imports).
    via: if given, collects the modules whose re-exports the path went through."""
    if depth > 12 or not segs: return None
    c = crates[m.crate]
    s0, rest = segs[0], segs[1:]
    if s0 == '::':
        if not rest or rest[0] not in c.aliases: return None
        cur, rest = crates[c.aliases[rest[0]]].root, rest[1:]
    elif s0 in ('crate', '$crate'): cur = c.root
    elif s0 == 'self': cur = m
    elif s0 == 'super':
        cur = m; i = 0
        while i < len(segs) and segs[i] == 'super':
            cur = cur.parent or cur; i += 1
        rest = segs[i:]
    elif s0 in m.children: cur = m.children[s0]
    elif s0 in m.bindings and m.bindings[s0] != segs:
        r = resolve(m, m.bindings[s0], crates, depth + 1, via=via)
        if r is None: return None
        cur, item = r
        if item is not None:
            return (cur, item) if not rest else None
    elif s0 in c.aliases: cur = crates[c.aliases[s0]].root
    elif s0 in m.items: return (m, s0) if len(segs) == 1 else None
    else:
        for g in m.globs:
            r = resolve(m, g + segs, crates, depth + 1, strict=True, via=via)
            if r: return r
        return None
    while rest and rest[0] in cur.children:
        cur = cur.children[rest[0]]; rest = rest[1:]
    if not rest: return (cur, None)
    name = rest[0]
    if name in cur.items: return (cur, name)
    if name in cur.bindings and cur.bindings[name] != (name,):
        r = resolve(cur, cur.bindings[name] + rest[1:], crates, depth + 1, strict, via)
        if r:
            if via is not None and cur is not m: via.append(cur)
            return r
    for g in cur.globs:
        r = resolve(cur, g + rest, crates, depth + 1, strict=True, via=via)
        if r:
            if via is not None and cur is not m: via.append(cur)
            return r
    return None if strict else (cur, name)


def main(argv):
    global ROOT
    a = list(argv)
    if not a: print(__doc__); sys.exit(2)
    opt = lambda k, d=None: a[a.index(k) + 1] if k in a else d
    many = lambda k: [a[i + 1] for i, x in enumerate(a) if x == k]
    meta = json.load(open(a[0]))
    deadmods.configure(a)
    File.cache.clear()  # file texts are read per run: another checkout (or revision) may reuse the same paths
    api_roots, top = set(many('--api-root')), int(opt('--top', '15'))
    reference_roots = many('--reference-root')
    ROOT = meta['workspace_root']
    pk = {p['id']: p for p in meta['packages']}
    ws = [pk[i] for i in meta['workspace_members']]
    lib_of = {}
    for p in ws:
        for t in p['targets']:
            if set(t['kind']) & LIB_KINDS: lib_of[p['name']] = t['name'].replace('-', '_')
    def aliases_for(deps, own=None):
        al = {}
        for d in deps:
            if d['name'] in lib_of: al[(d.get('rename') or d['name']).replace('-', '_')] = lib_of[d['name']]
        if own in lib_of: al[lib_of[own]] = lib_of[own]
        return al
    crates = {}
    for p in ws:
        for t in p['targets']:
            if set(t['kind']) & LIB_KINDS:
                n = lib_of[p['name']]
                crates[n] = Crate(n, p['name'], 'lib', aliases_for([d for d in p['dependencies'] if d['kind'] != 'dev']), t['src_path'])
    for p in ws:
        for t in p['targets']:
            k = set(t['kind'])
            if k & LIB_KINDS or 'custom-build' in k: continue
            kind = 'bin' if 'bin' in k else 'test'
            n = f"{p['name']}[{'/'.join(sorted(k))} {t['name']}]"
            deps = p['dependencies'] if kind == 'test' else [d for d in p['dependencies'] if d['kind'] != 'dev']
            crates[n] = Crate(n, p['name'], kind, aliases_for(deps, p['name']), t['src_path'])
    # non-member packages under the root that depend on members by path
    member_manifests = {os.path.realpath(p['manifest_path']) for p in ws}
    seen = set()
    for r, ds, fs in corpus_walk(ROOT):
        if 'Cargo.toml' not in fs: continue
        man = os.path.realpath(os.path.join(r, 'Cargo.toml'))
        if man in member_manifests or man in seen or proof_source(ROOT, man): continue
        seen.add(man)
        try: t = tomllib.load(open(man, 'rb'))
        except (OSError, ValueError): continue
        if 'package' not in t: continue
        deps = []
        for sec in [t.get('dependencies', {}), t.get('dev-dependencies', {})]:
            for k, v in sec.items():
                if isinstance(v, dict) and 'path' in v:
                    name = v.get('package', k)
                    if name in lib_of: deps.append({'name': name, 'rename': k if k != name else None})
        if not deps: continue
        harness = bool(t['package'].get('metadata', {}).get('cargo-fuzz'))
        d = os.path.dirname(man)
        bins = [(b.get('name'), os.path.join(d, b['path'])) for b in t.get('bin', []) if 'path' in b]
        if not bins and os.path.isfile(os.path.join(d, 'src/main.rs')): bins = [(t['package']['name'], os.path.join(d, 'src/main.rs'))]
        for bn, bp in bins:
            if not os.path.isfile(bp): continue
            n = f"{t['package']['name']}[external {bn}]"
            crates[n] = Crate(n, t['package']['name'], 'harness' if harness else 'bin', aliases_for(deps), bp)

    mods = [m for c in crates.values() for m in c.mods]
    byid = {m.id: m for m in mods}
    # macro definitions: name -> module (exported ones are visible to dependents too)
    macro_def = defaultdict(list)
    for m in mods:
        for name, (kind, how, pos) in m.items.items():
            if kind == 'macro': macro_def[name].append(m)
    E = defaultdict(lambda: {'refs': 0, 'test_refs': 0, 'items': Counter(), 'sites': [], 'test_sites': [], 'kinds': Counter(),
                             'used_items': Counter(), 'used_sites': []})
    live_edges = defaultdict(set); via_test = defaultdict(set)

    def glob_targets(m, segs):
        """The (module, item) pairs a `use path::*` brings in that `m` names: an item, a child module or a `use`
        binding of the target module (followed to where it is defined). None names nothing; a glob over an item
        (`use Enum::*`) keeps one edge to the item's module."""
        r = resolve(m, segs, crates)
        if r is None: return []
        t, item = r
        if item is not None: return [r]
        out = []
        for name in sorted(m.words & (set(t.items) | set(t.children) | set(t.bindings))):
            if name in t.items: out.append((t, name))
            elif name in t.children: out.append((t.children[name], None))
            else:
                b = resolve(t, t.bindings[name], crates)
                if b: out.append(b)
        return out

    for m in mods:
        resolved = []
        for segs, pos, kind in m.uses:
            test = m.test or m.file.in_test(pos) or crates[m.crate].kind == 'test'
            if kind == 'macro':
                defs = [d for d in macro_def.get(segs[0], ()) if d.crate == m.crate or crates[m.crate].aliases.get(d.crate) == d.crate]
                if not defs: continue
                r = (defs[0], segs[0])
            else:
                via = []
                r = resolve(m, segs, crates, via=via)
                for v in via:  # a re-export lives when a path goes through it
                    if v is not m: (via_test if test else live_edges)[m.id].add(v.id)
            if r is not None: resolved.append((r, pos, kind, test))
        for segs, pos in m.glob_uses:
            test = m.test or m.file.in_test(pos) or crates[m.crate].kind == 'test'
            resolved += [(r, pos, 'use', test) for r in glob_targets(m, segs)]
        for (t, item), pos, kind, test in resolved:
            if t is m: continue
            e = E[(m.id, t.id)]
            e['kinds'][kind] += 1
            if test:
                e['test_refs'] += 1
                if len(e['test_sites']) < 3: e['test_sites'].append(m.site(pos))
            else:
                e['refs'] += 1
                if len(e['sites']) < 3: e['sites'].append(m.site(pos))
            if item: e['items'][item] += 1
            if kind != 'reexport' and not test:
                if item: e['used_items'][item] += 1
                if len(e['used_sites']) < 3: e['used_sites'].append(m.site(pos))
        for segs, pos in m.impls:
            r = resolve(m, segs, crates) if len(segs) > 1 or segs[0] not in m.items else (m, segs[0])
            if r and r[0] is not m and r[0].crate == m.crate: live_edges[r[0].id].add(m.id)

    def prod_use(e): return e['refs'] > 0 and (e['kinds']['use'] + e['kinds']['path'] + e['kinds']['macro']) > 0
    prod = defaultdict(set); test_adj = defaultdict(set); reexp = defaultdict(set)
    for (s, t), e in E.items():
        if e['refs'] and prod_use(e): prod[s].add(t)
        if e['refs'] and e['kinds']['reexport']: reexp[s].add(t)
        if e['test_refs'] or e['refs']: test_adj[s].add(t)
    rin = defaultdict(set)
    for s, ts in prod.items():
        for t in ts: rin[t].add(s)

    # liveness
    def reach(start, adj_list):
        seen = set(start); stack = list(start)
        while stack:
            n = stack.pop()
            for adj in adj_list:
                for t in adj.get(n, ()):
                    if t not in seen: seen.add(t); stack.append(t)
        return seen
    prod_roots = {c.root.id for c in crates.values() if c.kind == 'bin'}
    prod_roots |= {m.id for c in crates.values() if c.kind == 'lib' and c.pkg in api_roots for m in c.mods if m.public()}
    # Reference roots: modules whose source path, or `crate::module` path, a reference-root file mentions.
    ref_roots = set()
    if reference_roots:
        refs = deadmods.reference_mentions(ROOT, reference_roots)
        for m in mods:
            if crates[m.crate].kind == 'lib' and not m.test and m.region == (0, len(m.file.st)) \
                    and deadmods.mentioned(refs['stems'], os.path.relpath(m.file.path, ROOT)):
                ref_roots.add(m.id)
        for pth in refs['rust']:
            segs = [x for x in pth.split('::') if x]
            c = crates.get(segs[0]) if segs else None
            if c is None or c.kind != 'lib': continue
            cur = c.root
            for x in segs[1:]:
                if x not in cur.children: break
                cur = cur.children[x]
            if not cur.test: ref_roots.add(cur.id)
    live_unreferenced = reach(prod_roots, [prod, reexp, live_edges])
    live = reach(prod_roots | ref_roots, [prod, reexp, live_edges])
    live_bin = reach({c.root.id for c in crates.values() if c.kind == 'bin'}, [prod, reexp, live_edges])
    harness_roots = {c.root.id for c in crates.values() if c.kind == 'harness'}
    live_h = reach(harness_roots, [prod, reexp, live_edges])
    test_roots = {c.root.id for c in crates.values() if c.kind == 'test'} | {m.id for m in mods if m.test}
    live_t = reach(test_roots | prod_roots | harness_roots, [test_adj, reexp, live_edges, via_test])
    def state(m):
        if crates[m.crate].kind != 'lib': return 'root'
        if m.id in live_unreferenced: return 'live'
        if m.test: return 'test'
        if not m.items and not m.uses and m.children: return 'namespace'
        if m.id in live: return 'referenced'
        if m.id in live_h: return 'harness-only'
        if m.id in live_t: return 'test-only'
        return 'dead'

    lib_mods = [m for m in mods if crates[m.crate].kind == 'lib']
    out = {'modules': [], 'edges': [], 'cycles': {}, 'surface': {}, 'rules': []}
    pr = lambda *x: print(*x)

    pr(f"== MODULES: {len(lib_mods)} library modules in {sum(1 for c in crates.values() if c.kind == 'lib')} crates; "
       f"{sum(1 for c in crates.values() if c.kind != 'lib')} consumer targets: " + ', '.join(sorted(n for n, c in crates.items() if c.kind != 'lib')))
    pr(f"{'module':52} {'lines':>5} {'in':>3} {'out':>3} {'vis':10} {'state':12} {'bins':4} cfg")
    for m in sorted(lib_mods, key=lambda m: m.id):
        st = state(m)
        cfg = ','.join(x for x in m.cfg)
        pr(f"{m.id:52} {m.lines():5} {len(rin[m.id]):3} {len(prod[m.id]):3} {m.vis + ('*' if m.public() else ''):10} {st:12} {'yes' if m.id in live_bin else '-':4} {cfg}")
        out['modules'].append({'id': m.id, 'file': m.site(m.region[0]), 'lines': m.lines(), 'fan_in': sorted(rin[m.id]),
                               'fan_out': sorted(prod[m.id]), 'vis': m.vis, 'public': m.public(), 'state': st, 'bin_reached': m.id in live_bin, 'cfg': m.cfg,
                               'test': m.test, 'items': len(m.items),
                               'pub_items': sum(1 for k, v, p in m.items.values() if v == 'pub'),
                               'defs': {n: [k, v] for n, (k, v, p) in sorted(m.items.items())}})
    pr("  (vis*: reachable as pub from the crate root; in/out: distinct modules, production use edges;"
       " bins: reached from a bin target, not only through an --api-root)")

    pr(f"\n== HUBS (top {top} by distinct production users; user: refs [items])")
    for m in sorted(lib_mods, key=lambda m: (-len(rin[m.id]), m.id))[:top]:
        if not rin[m.id]: break
        pr(f"{m.id}  in={len(rin[m.id])}  lines={m.lines()}")
        for s in sorted(rin[m.id], key=lambda s: -E[(s, m.id)]['refs']):
            e = E[(s, m.id)]
            pr(f"    {s:50} {e['refs']:4}  {', '.join(n for n, _ in e['items'].most_common(6))}")

    pr("\n== USES (each module's production dependencies: refs [items]; '+N test' counts test-only refs)")
    for m in sorted(mods, key=lambda m: m.id):
        targets = sorted({t for (s, t) in E if s == m.id}, key=lambda t: (-E[(m.id, t)]['refs'], t))
        if not targets: continue
        pr(m.id + ('  [test]' if m.test else ''))
        for t in targets:
            e = E[(m.id, t)]
            kinds = ','.join(k for k in ('use', 'path', 'macro', 'reexport') if e['kinds'][k])
            pr(f"    -> {t:48} {e['refs']:4}{(' +' + str(e['test_refs']) + ' test') if e['test_refs'] else '':10} ({kinds}) "
               f"{', '.join(n for n, _ in e['items'].most_common(8))}")
    for (s, t), e in sorted(E.items()):
        out['edges'].append({'from': s, 'to': t, 'refs': e['refs'], 'test_refs': e['test_refs'], 'kinds': dict(e['kinds']),
                             'items': dict(e['items']), 'sites': e['sites'], 'test_sites': e['test_sites']})

    def sccs(adj, nodes):
        idx, low, st, on, res, i = {}, {}, [], set(), [], [0]
        sys.setrecursionlimit(100000)
        def sc(v):
            idx[v] = low[v] = i[0]; i[0] += 1; st.append(v); on.add(v)
            for w in adj.get(v, ()):
                if w not in idx: sc(w); low[v] = min(low[v], low[w])
                elif w in on: low[v] = min(low[v], idx[w])
            if low[v] == idx[v]:
                s = []
                while True:
                    w = st.pop(); on.discard(w); s.append(w)
                    if w == v: break
                if len(s) > 1: res.append(sorted(s))
        for v in sorted(nodes):
            if v not in idx: sc(v)
        return res
    nodes = {m.id for m in lib_mods}
    anc = {m.id: {x.id for x in m.ancestors()} for m in mods}
    no_anc = {s: {t for t in ts if t not in anc[s] and s not in anc.get(t, ())} for s, ts in prod.items()}
    for label, adj in (('all production use edges', prod), ('without ancestor/descendant edges', no_anc)):
        cs = sccs(adj, nodes)
        out['cycles'][label] = cs
        pr(f"\n== CYCLES ({label}): {len(cs)}")
        for c in cs:
            pr(f"  SCC of {len(c)}: {', '.join(c)}")
            for s in c:
                for t in sorted(adj.get(s, ())):
                    if t in c:
                        e = E[(s, t)]
                        pr(f"      {s} -> {t}  refs={e['refs']}  [{', '.join(n for n, _ in e['items'].most_common(5))}]  at {', '.join(e['sites'][:2])}")

    pr("\n== SURFACE (per crate: pub-reachable modules / all; module-level pub items in them; pub use; pub methods;"
       " what names it from outside the crate)")
    ext_items = defaultdict(set); ext_mods = defaultdict(set)
    for (s, t), e in E.items():
        sm, tm = byid[s], byid[t]
        if sm.crate != tm.crate and (e['refs'] or e['test_refs']):
            ext_mods[t].add(s)
            for it in e['items']: ext_items[t].add(it)
    def exports(m, seen):
        """What `m` makes nameable as `m::Item`: (defining module, item) pairs from its pub items and pub use,
        and the modules it re-exports whole with `pub use path::*` (their macro-made items included)."""
        if m.id in seen: return set()
        seen.add(m.id)
        ex = {(m.id, n) for n, (k, v, p) in m.items.items() if v == 'pub'}
        for n in m.pub_bindings:
            r = resolve(m, m.bindings[n], crates)
            if r and r[1]: ex.add((r[0].id, r[1]))
            ex.add((None, n))
        for g in m.pub_globs:
            r = resolve(m, g, crates)
            if r and r[1] is None: ex |= {(r[0].id, '*')} | exports(r[0], seen)
        return ex
    for c in sorted((c for c in crates.values() if c.kind == 'lib'), key=lambda c: c.name):
        pubm = [m for m in c.mods if m.public() and not m.test]
        surface = {(m.id, n) for m in pubm for n, (k, v, p) in m.items.items() if v == 'pub'}
        for m in pubm:
            for n in m.pub_bindings:
                r = resolve(m, m.bindings[n], crates)
                if r and r[1] and r[0].crate == c.name: surface.add((r[0].id, r[1]))
        items = sorted(surface)
        used_items = [(t, n) for t, n in items if n in ext_items[t]]
        unused_by_mod = Counter(t for t, n in items if n not in ext_items[t])
        used_mods = [m for m in pubm if ext_mods[m.id]]
        s = {'modules': len([m for m in c.mods if not m.test]), 'pub_modules': len(pubm),
             'pub_modules_named_outside': len(used_mods), 'pub_items': len(items), 'pub_items_named_outside': len(used_items),
             'pub_use': sum(m.pub_uses for m in pubm), 'pub_methods': sum(m.pub_methods for m in c.mods if not m.test),
             'pub_modules_never_named_outside': [m.id for m in pubm if not ext_mods[m.id] and m.parent is not None],
             'pub_items_never_named_outside_by_module': dict(unused_by_mod.most_common())}
        # Facade: items something outside the crate names that the crate root does not export.
        at_root = exports(c.root, set())
        root_names = {n for _, n in at_root}
        s['named_outside_not_at_root'] = sorted(f'{t}::{n}' for t, n in used_items
                                                if (t, n) not in at_root and (t, '*') not in at_root and n not in root_names)
        # Of those, the ones a pub module directly under the root exports: a namespace the crate may declare
        # deliberate (the endgame's `facade` rule, `namespaces`), such as two codecs whose functions share names.
        top_ex = {m.id: exports(m, set()) for m in pubm if m.parent is c.root}
        s['named_outside_in_namespace'] = {}
        for x in s['named_outside_not_at_root']:
            t, n = x.rsplit('::', 1)
            for mid, ex in sorted(top_ex.items()):
                if (t, n) in ex or (t, '*') in ex:
                    s['named_outside_in_namespace'][x] = mid; break
        s['pub_items_never_named_outside'] = sorted(f'{t}::{n}' for t, n in items if n not in ext_items[t])
        out['surface'][c.name] = s
        pr(f"{c.name}: modules={s['modules']} pub-reachable={s['pub_modules']} (named outside: {s['pub_modules_named_outside']}); "
           f"pub items incl. re-exported={s['pub_items']} (named outside: {s['pub_items_named_outside']}); pub use={s['pub_use']}; pub methods={s['pub_methods']}")
        if unused_by_mod:
            pr(f"    pub items nothing outside names, by defining module: " + ', '.join(f'{k} {v}' for k, v in unused_by_mod.most_common(12)))
        if s['pub_modules_never_named_outside']:
            pr(f"    pub modules nothing outside {c.name} names: {', '.join(s['pub_modules_never_named_outside'])}")
        for m in pubm:
            if ext_mods[m.id]:
                pr(f"    {m.id} named by: {', '.join(sorted(ext_mods[m.id]))}")

    pr("\n== LIVENESS (production roots: bin targets" + (', api roots ' + ','.join(sorted(api_roots)) if api_roots else '') + ")")
    for st_ in ('dead', 'test-only', 'harness-only') + (('referenced',) if reference_roots else ()):
        xs = [m for m in lib_mods if state(m) == st_]
        pr(f"{st_.upper()}: {len(xs)} modules, {sum(m.lines() for m in xs)} lines")
        for m in xs:
            users = sorted(s for (s, t) in E if t == m.id)
            pr(f"  {m.id}  ({m.lines()} lines, {m.site(m.region[0])})" + (f"  named by: {', '.join(users[:5])}" if users else ''))

    rules_file = opt('--rules')
    if rules_file:
        rules = json.load(open(rules_file))
        pr(f"\n== RULES ({rules_file}): {len(rules)}")
        for r in rules:
            def match(mid, pats):
                return any(p == '*' or mid == p.rstrip('$') or (not p.endswith('$') and mid.startswith(p + '::')) for p in pats)
            hits = []
            for (s, t), e in sorted(E.items()):
                refs = e['refs'] + (e['test_refs'] if r.get('include_tests') else 0)
                if not refs or not match(s, r['from']) or match(s, r.get('except_from', [])): continue
                named = e['used_items'] if r.get('ignore_reexports') else e['items']
                if r.get('items') and not set(r['items']) & set(named): continue
                if match(t, r['to']) and not match(t, r.get('except_to', [])) and not (r.get('ignore_reexports') and not prod_use(e)):
                    which = sorted(set(r.get('items') or named) & set(named))
                    hits.append((s, t, refs, (e['used_sites'] if r.get('ignore_reexports') else e['sites']) or e['test_sites'], which))
            out['rules'].append({'id': r['id'], 'why': r.get('why', ''), 'violations': [list(h) for h in hits]})
            pr(f"{r['id']}: {len(hits)} violating edges  -- {r.get('why', '')}")
            for s, t, n, sites, which in hits: pr(f"    {s} -> {t}  refs={n}  [{', '.join(which[:6])}]  at {', '.join(sites[:2])}")
    if '--json' in a: json.dump(out, open(opt('--json'), 'w'), indent=1)

