"""The per-repository config: one JSON file. See README.md for every key.

A value that names a file (a boundary policy, the module rules, the endgame, proof bindings) is either inline
JSON or a path: `tree:<path>` reads the file from the analysed revision's tree, any other path is relative
to the config file.
"""
import json, os

SECTIONS = {
    'format': None, 'name': None, 'about': None,
    'workspace': {'manifest', 'first_party', 'proof_dirs', 'ignore_dirs'},
    'edges': {'thin_refs'},
    'spine': {'start', 'probes', 'thin_refs', 'top'},
    'whatif': {'keep', 'skip_from'},
    'hubs': {'crates'},
    'closure': set(),
    'boundaries': None,
    'god_objects': {'top', 'max_methods', 'max_lines', 'max_impl_files', 'enforce'},
    'liveness': {'runs', 'skip_dirs', 'proof_bindings', 'top', 'module_rules', 'reference_roots'},
    'endgame': None,
}


class ConfigError(ValueError):
    pass


def load(path):
    with open(path) as f:
        cfg = json.load(f)
    if not isinstance(cfg, dict) or cfg.get('format') != 1:
        raise ConfigError(f'{path}: a config is a JSON object with "format": 1')
    problems = [f'unknown key {k}' for k in cfg if k not in SECTIONS]
    for k, keys in SECTIONS.items():
        if keys is None or k not in cfg: continue
        if not isinstance(cfg[k], dict):
            problems.append(f'{k} must be an object'); continue
        problems += [f'unknown key {k}.{x}' for x in cfg[k] if x not in keys]
    for i, b in enumerate(cfg.get('boundaries', [])):
        if not isinstance(b, dict) or not {'name', 'policy'} <= set(b) or set(b) - {'name', 'policy', 'enforce'}:
            problems.append(f'boundaries[{i}] needs name and policy (and optional enforce)')
    for i, r in enumerate(cfg.get('liveness', {}).get('runs', [])):
        roots = r.get('api_roots') if isinstance(r, dict) else None
        if not isinstance(r, dict) or 'name' not in r or not (roots == 'members' or isinstance(roots, list)):
            problems.append(f'liveness.runs[{i}] needs name and api_roots ("members" or a list)')
    refs = cfg.get('liveness', {}).get('reference_roots', [])
    if not isinstance(refs, list) or not all(isinstance(x, str) and x.lstrip('!') and not os.path.isabs(x.lstrip('!'))
                                             for x in refs):
        problems.append('liveness.reference_roots must be a list of globs relative to the checkout (`!glob` excludes)')
    ws = cfg.setdefault('workspace', {})
    for k in ('proof_dirs', 'ignore_dirs'):
        if not isinstance(ws.setdefault(k, []), list): problems.append(f'workspace.{k} must be a list')
    if problems:
        raise ConfigError(f'{path}: ' + '; '.join(problems))
    cfg['_dir'] = os.path.dirname(os.path.abspath(path))
    cfg['_path'] = os.path.abspath(path)
    return cfg


def resolve(cfg, spec, tree):
    """Inline JSON as is; `tree:<path>` from the analysed tree; anything else relative to the config file."""
    if not isinstance(spec, str):
        return spec
    path = os.path.join(tree, spec[5:]) if spec.startswith('tree:') else os.path.join(cfg['_dir'], spec)
    with open(path) as f:
        return json.load(f)
