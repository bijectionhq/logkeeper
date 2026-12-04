#!/usr/bin/env python3
"""Normal internal dependencies whose references occur only in test code (heuristic).

usage: python3 -I testonly.py <workspace-root> [crates.json] [prod_test_refs.json]

Test code is: files whose path under src/ looks like a test file (tests.rs, *_tests.rs, test_*.rs,
tests/, testing/), and everything after a `#[cfg(test)]` line in a production file (crude: test modules
usually come last). Writes prod_test_refs.json: edge -> [production refs, test refs].
"""
import glob, json, os, re, sys
root = sys.argv[1]
C = json.load(open(sys.argv[2] if len(sys.argv) > 2 else 'crates.json'))
out = sys.argv[3] if len(sys.argv) > 3 else 'prod_test_refs.json'
def split_src(d):
    prod = []; test = []
    base = os.path.normpath(os.path.join(root, d, 'src'))
    for f in glob.glob(f"{base}/**/*.rs", recursive=True):
        t = open(f, errors='ignore').read()
        rel = os.path.relpath(f, base)
        if re.search(r'(^|/)(tests?|testing|test_\w+|\w+_tests?)(\.rs|/)', rel): test.append(t); continue
        parts = re.split(r'^\s*#\[cfg\((?:any\()?test[^\]]*\]\s*$', t, flags=re.M)
        prod.append(parts[0]); test.extend(parts[1:])
    return "\n".join(prod), "\n".join(test)
S = {n: split_src(c['dir']) for n, c in C.items()}
res = {}
for n, c in C.items():
    for p, v in c['normal_int'].items():
        pats = [re.compile(r'\b' + re.escape(a) + r'::') for a in {v['alias'].replace('-', '_'), C[p]['lib_name']}]
        res[(n, p)] = (sum(len(x.findall(S[n][0])) for x in pats), sum(len(x.findall(S[n][1])) for x in pats))
testonly = [(k, v) for k, v in res.items() if v[0] == 0 and v[1] > 0]
print("normal deps used ONLY in test code (heuristic):", len(testonly))
for (a, b), v in sorted(testonly): print(f"  {a} -> {b}  test_refs={v[1]}")
print("all normal internal edges (prod refs, test refs):")
for (a, b), v in sorted(res.items()): print(f"  {a} -> {b}  prod={v[0]} test={v[1]}")
json.dump({f"{a}->{b}": v for (a, b), v in res.items()}, open(out, 'w'))
