#!/usr/bin/env python3
"""God-object smell: types with the most inherent methods, impl lines and impl files. Reads git blobs at a rev.

usage: python3 -I god_objects.py --repo <git-dir> [--top N] [rev]   (rev defaults to HEAD)

Production code only: test files (tests.rs, *_tests.rs, tests/) and `#[cfg(test)]` blocks are dropped.
For every `impl` block it records the type, whether it is inherent or a trait impl, the methods declared
at the block's top level and the block's lines. Per type it reports inherent files, blocks, methods and
lines, trait impls, and where the type is defined. Types are matched by (crate, name): two types
with one name in one crate are merged and flagged HOMONYM. The study's original measure was "inherent impls spread
over many files"; with few crates, method count and impl lines carry more signal.
"""
import collections, importlib.util, os, re, sys
here = os.path.dirname(os.path.abspath(__file__))
def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path); m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m); return m
gm = load('gm', os.path.join(here, 'graph_metrics.py'))
dm = load('deadmods', os.path.join(here, '..', 'tools', 'deadmods.py'))
top_n = int(gm.arg('--top', '30'))
revs = [a for i, a in enumerate(sys.argv[1:], 1) if not a.startswith('--') and sys.argv[i - 1] not in ('--repo', '--top')]
rev = revs[0] if revs else 'HEAD'
pk = gm.packages(rev)
files = []
for n, (d, t) in pk.items():
    prefix = ('' if d == '.' else d + '/') + 'src'
    for f in gm.git('ls-tree', '-r', '--name-only', rev, '--', prefix).decode().split('\n'):
        b = os.path.basename(f)
        if f.endswith('.rs') and '/tests/' not in f and b != 'tests.rs' and not b.endswith('_tests.rs'):
            files.append((n, f))
IMPL = re.compile(r'^[ \t]*(?:unsafe\s+)?impl\b', re.M)
DEF = re.compile(r'^[ \t]*(?:pub(?:\s*\([^)]*\))?\s+)?(?:struct|enum|union|trait|type)\s+([A-Za-z_]\w*)', re.M)
def cfg_test_spans(st):
    out = []
    for m in re.finditer(r'#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]', st):
        i = st.find('{', m.end()); semi = st.find(';', m.end())
        if i < 0 or 0 <= semi < i: continue
        out.append((m.start(), dm.block_end(st, i)))
    return out
def generic_end(s, i):
    """Skip a balanced <...> starting at s[i] == '<'."""
    d = 0
    while i < len(s):
        if s[i] == '<': d += 1
        elif s[i] == '>' and s[i - 1] != '-':
            d -= 1
            if d == 0: return i + 1
        i += 1
    return i
blocks = collections.defaultdict(lambda: dict(files=set(), blocks=0, methods=0, lines=0, traits=set(), crates=set()))
defined = collections.defaultdict(set)
for crate, f in files:
    raw = gm.git('show', f'{rev}:{f}').decode(errors='ignore')
    st = dm.mask_spans(dm.strip(raw), cfg_test_spans(dm.strip(raw)))
    for m in DEF.finditer(st): defined[(crate, m.group(1))].add(f'{f}:{st.count(chr(10), 0, m.start()) + 1}')
    for m in IMPL.finditer(st):
        i = m.end()
        while i < len(st) and st[i] in ' \t\n': i += 1
        if i < len(st) and st[i] == '<': i = generic_end(st, i)
        brace = st.find('{', i)
        if brace < 0: continue
        header = st[i:brace]
        header = re.split(r'\bwhere\b', header)[0]
        trait = None
        if re.search(r'\bfor\b', header):
            trait, header = re.split(r'\bfor\b', header, maxsplit=1)
            trait = re.sub(r'<.*', '', trait).strip().split('::')[-1].lstrip('!')
        ty = re.sub(r'<.*', '', header, flags=re.S).strip().lstrip('&').replace('dyn ', '').strip()
        ty = ty.split('::')[-1]
        if not re.fullmatch(r'[A-Z]\w*', ty or ''): continue
        end = dm.block_end(st, brace)
        body = st[brace + 1:end - 1]
        depth = 0; methods = 0
        for tok in re.finditer(r'[{}]|\bfn\b', body):
            t = tok.group()
            if t == '{': depth += 1
            elif t == '}': depth -= 1
            elif depth == 0: methods += 1
        b = blocks[(crate, ty)]; b['crates'].add(crate)
        if trait: b['traits'].add(trait)
        else:
            b['files'].add(f); b['blocks'] += 1; b['methods'] += methods
            b['lines'] += st.count('\n', brace, end) + 1
rows = sorted(blocks.items(), key=lambda kv: (-kv[1]['methods'], -kv[1]['lines']))[:top_n]
print(f"rev {rev}: {len(files)} production files, {len(blocks)} types with impls")
print(f"{'crate::type':44} {'methods':>7} {'lines':>6} {'files':>5} {'blocks':>6} {'traits':>6}  defined at / impl files")
for (crate, t), b in rows:
    defs = sorted(defined.get((crate, t), ()))
    where = (', '.join(defs[:3]) or '?') + (f'  [HOMONYM: {len(defs)} definitions, counts merged]' if len(defs) > 1 else '')
    print(f"{crate + '::' + t:44} {b['methods']:7} {b['lines']:6} {len(b['files']):5} {b['blocks']:6} {len(b['traits']):6}  {where}")
    if len(b['files']) > 1: print(f"{'':44} impl files: {', '.join(sorted(b['files']))}")
