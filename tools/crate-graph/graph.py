#!/usr/bin/env python3
"""Parse the workspace crate graph from `cargo metadata --no-deps --format-version 1` into crates.json.

usage: python3 -I graph.py <metadata.json> [crates.json]

One entry per workspace member: its directory (relative to the workspace root), its lib and bin targets,
its features, the LOC and file count of its src/ tree, and its dependencies split by kind (normal, dev,
build), each with the alias it is imported under and whether it is optional. `*_int` keeps only the
dependencies on other workspace members. Target-specific dependencies are folded into their kind.
"""
import glob, json, os, sys

meta = json.load(open(sys.argv[1]))
out = sys.argv[2] if len(sys.argv) > 2 else 'crates.json'
root = meta['workspace_root']
members = set(meta['workspace_members'])
crates = {}
for p in meta['packages']:
    if p['id'] not in members: continue
    dirn = os.path.dirname(p['manifest_path'])
    deps = {'normal': {}, 'dev': {}, 'build': {}}
    for d in p['dependencies']:
        deps[d['kind'] or 'normal'][d['name']] = {'alias': d.get('rename') or d['name'], 'optional': d.get('optional', False),
                                                   'target': d.get('target')}
    loc = files = 0
    for f in glob.glob(f"{dirn}/src/**/*.rs", recursive=True):
        loc += sum(1 for _ in open(f, errors='ignore')); files += 1
    lib = next((t for t in p['targets'] if set(t['kind']) & {'lib', 'rlib', 'proc-macro', 'cdylib', 'staticlib'}), None)
    crates[p['name']] = dict(
        dir=os.path.relpath(dirn, root), manifest=os.path.relpath(p['manifest_path'], root),
        lib=lib is not None, lib_name=(lib['name'] if lib else p['name']).replace('-', '_'),
        lib_path=os.path.relpath(lib['src_path'], root) if lib else None,
        bins=[t['name'] for t in p['targets'] if 'bin' in t['kind']],
        targets=[{'name': t['name'], 'kind': t['kind'], 'src_path': os.path.relpath(t['src_path'], root)} for t in p['targets']],
        features=p.get('features', {}), loc=loc, files=files, desc=p.get('description') or '', **deps)
names = set(crates)
for c in crates.values():
    for k in ('normal', 'dev', 'build'):
        c[k + '_int'] = {n: v for n, v in c[k].items() if n in names}
json.dump(crates, open(out, 'w'), indent=1)
print(f"{len(crates)} workspace crates: " + ', '.join(f"{n} ({c['dir']}, {c['loc']} LOC)" for n, c in sorted(crates.items())))
