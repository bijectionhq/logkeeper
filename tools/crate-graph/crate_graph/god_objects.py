"""God-object smell: types with the most inherent methods, impl lines and impl files, in production code.

Test files (tests.rs, *_tests.rs, tests/) and `#[cfg(test)]` blocks are left out. For every `impl` block it
records the type, whether it is inherent or a trait impl, the methods at the block's top level and the
block's lines. Types are keyed by (crate, name): two types with one name in one crate are merged and flagged
HOMONYM. The study's first measure was inherent impls spread over many files; method count and impl lines
carry more signal when crates are few. Config: `top`, and optional thresholds `max_methods`, `max_lines`
and `max_impl_files`; a type over a threshold is a violation (report only unless `enforce`).
"""
import collections, os, re

from .deadmods import block_end, mask_spans, strip

IMPL = re.compile(r'^[ \t]*(?:unsafe\s+)?impl\b', re.M)
DEF = re.compile(r'^[ \t]*(?:pub(?:\s*\([^)]*\))?\s+)?(?:struct|enum|union|trait|type)\s+([A-Za-z_]\w*)', re.M)
CFG_TEST = re.compile(r'#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]')


def _test_spans(st):
    out = []
    for m in CFG_TEST.finditer(st):
        i, semi = st.find('{', m.end()), st.find(';', m.end())
        if i < 0 or 0 <= semi < i: continue
        out.append((m.start(), block_end(st, i)))
    return out


def _generic_end(s, i):
    d = 0
    while i < len(s):
        if s[i] == '<': d += 1
        elif s[i] == '>' and s[i - 1] != '-':
            d -= 1
            if d == 0: return i + 1
        i += 1
    return i


def god_objects(ws, cfg, done):
    types = collections.defaultdict(lambda: dict(files=set(), blocks=0, methods=0, lines=0, traits=set()))
    defined = collections.defaultdict(set)
    nfiles = 0
    for crate in ws.first_party:
        for path in ws.files(crate):
            rel = os.path.relpath(path, ws.root)
            b = os.path.basename(rel)
            if '/tests/' in rel or b == 'tests.rs' or b.endswith('_tests.rs'): continue
            nfiles += 1
            st = strip(ws.text(path))
            st = mask_spans(st, _test_spans(st))
            for m in DEF.finditer(st):
                defined[(crate, m.group(1))].add(f'{rel}:{st.count(chr(10), 0, m.start()) + 1}')
            for m in IMPL.finditer(st):
                i = m.end()
                while i < len(st) and st[i] in ' \t\n': i += 1
                if i < len(st) and st[i] == '<': i = _generic_end(st, i)
                brace = st.find('{', i)
                if brace < 0: continue
                header = re.split(r'\bwhere\b', st[i:brace])[0]
                trait = None
                if re.search(r'\bfor\b', header):
                    trait, header = re.split(r'\bfor\b', header, maxsplit=1)
                    trait = re.sub(r'<.*', '', trait).strip().split('::')[-1].lstrip('!')
                ty = re.sub(r'<.*', '', header, flags=re.S).strip().lstrip('&').replace('dyn ', '').strip().split('::')[-1]
                if not re.fullmatch(r'[A-Z]\w*', ty or ''): continue
                end = block_end(st, brace)
                body, depth, methods = st[brace + 1:end - 1], 0, 0
                for tok in re.finditer(r'[{}]|\bfn\b', body):
                    t = tok.group()
                    if t == '{': depth += 1
                    elif t == '}': depth -= 1
                    elif depth == 0: methods += 1
                row = types[(crate, ty)]
                if trait:
                    row['traits'].add(trait)
                else:
                    row['files'].add(rel); row['blocks'] += 1; row['methods'] += methods
                    row['lines'] += st.count('\n', brace, end) + 1
    rows = []
    for (crate, ty), r in types.items():
        defs = sorted(defined.get((crate, ty), ()))
        rows.append({'type': f'{crate}::{ty}', 'methods': r['methods'], 'lines': r['lines'], 'impl_files': sorted(r['files']),
                     'blocks': r['blocks'], 'trait_impls': len(r['traits']), 'defined_at': defs, 'homonym': len(defs) > 1})
    rows.sort(key=lambda r: (-r['methods'], -r['lines'], r['type']))
    limits = {k: cfg[k] for k in ('max_methods', 'max_lines', 'max_impl_files') if k in cfg}
    measure = {'max_methods': lambda r: r['methods'], 'max_lines': lambda r: r['lines'],
               'max_impl_files': lambda r: len(r['impl_files'])}
    violations = [{'rule': k, 'message': f"{r['type']}: {measure[k](r)} > {v}", 'enforce': cfg.get('enforce', False)}
                  for r in rows for k, v in limits.items() if measure[k](r) > v]
    top = rows[:cfg.get('top', 30)]
    summary = {'production_files': nfiles, 'types_with_impls': len(rows), 'over_threshold': len(violations),
               'top': [f"{r['type']} ({r['methods']} methods)" for r in top[:5]]}
    text = [f"{nfiles} production files, {len(rows)} types with impls; thresholds {limits or 'none'}",
            f"{'crate::type':48} {'methods':>7} {'lines':>6} {'files':>5} {'blocks':>6} {'traits':>6}  defined at"]
    for r in top:
        where = (', '.join(r['defined_at'][:3]) or '?') + (f"  [HOMONYM: {len(r['defined_at'])} definitions, counts merged]"
                                                           if r['homonym'] else '')
        text.append(f"{r['type']:48} {r['methods']:7} {r['lines']:6} {len(r['impl_files']):5} {r['blocks']:6} "
                    f"{r['trait_impls']:6}  {where}")
        if len(r['impl_files']) > 1: text.append(f"{'':48} impl files: {', '.join(r['impl_files'])}")
    text.append(f'== OVER THRESHOLD: {len(violations)}')
    text += [f"  {v['rule']}: {v['message']}" for v in violations]
    return {'summary': summary, 'details': {'types': top}, 'violations': violations, 'text': text}
