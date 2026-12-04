"""Emit Cargo targets and a nextest filter for the scalar dispatch contracts."""

from functools import cache
import json
from pathlib import Path
import re
import sys


SIMD = re.compile(r'\bcfg(?:_attr)?!?\s*\([^;{}\[\]]*?\bfeature\s*=\s*"simd"')
# Attributes, signature and body of a rustfmt-formatted free function.
FREE_FN = re.compile(
    r'^(?:#\[[^\]]+\]\s*)*pub(?:\([^)]*\))? (?:const )?fn (\w+)\b(?:[^\n]*\{\}$|.*?^})',
    re.M | re.S,
)
TRAIT_HOOK = re.compile(r'^    fn (try_\w+)\b', re.M)
QUALIFIED = re.compile(r'\b(\w+)::\s*(\w+)\s*(?:::<|\()')
IMPORT = re.compile(r'\buse\s+([^;]+);')
# An absent leading mandatory feature makes the entire test harness empty.
CRATE_FEATURE = re.compile(r'^#!\[cfg\(\s*(?:all\(\s*(?:\w+\s*,\s*)*)?feature\s*=\s*"([^"]+)"', re.M)
MODULE = re.compile(r'^((?:#\[[^\]]+\]\s*)*)(?:pub(?:\([^)]*\))? )?mod (\w+);', re.M)


@cache
def source(path):
    return re.sub(r'//[^\n]*|/\*.*?\*/', '', path.read_text(), flags=re.S)


def dispatch_entries(sources):
    """Include callers of cfg-switched free functions and fallible field hooks."""
    functions, hooks = set(), set()
    for body in sources:
        if SIMD.search(body):
            hooks.update(TRAIT_HOOK.findall(body))
            functions.update(m[1] for m in FREE_FN.finditer(body) if SIMD.search(m[0]))
    return functions, hooks


def module_sources(root):
    """Follow rustfmt module declarations from a Cargo target's crate root."""
    pending = [('', root, root.parent)]
    while pending:
        prefix, path, directory = pending.pop()
        body = source(path)
        yield prefix, body
        for literal in re.findall(r'\binclude!\(\s*"([^"]+)"\s*\)', body):
            child = (path.parent / literal).resolve()
            pending.append((prefix, child, child.parent))
        for attrs, name in MODULE.findall(body):
            alias = re.search(r'#\[path\s*=\s*"([^"]+)"\]', attrs)
            if alias:
                child = (path.parent / alias[1]).resolve()
                pending.append((prefix + name + '::', child, child.parent))
                continue
            folder = directory / name
            for child in (folder.with_suffix('.rs'), folder / 'mod.rs'):
                if child.is_file():
                    pending.append((prefix + name + '::', child, folder))


def select(packages, enabled):
    libraries = {
        pkg['name']: Path(next(t['src_path'] for t in pkg['targets'] if 'lib' in t['kind']))
        for pkg in packages
    }
    sources = {name: list(module_sources(lib)) for name, lib in libraries.items()}
    functions, hooks = dispatch_entries(body for modules in sources.values() for _, body in modules)
    entries = functions | hooks

    def relevant(body):
        if SIMD.search(body):
            return True
        # A free function can be imported, passed by pointer or called through
        # its module. Associated calls such as Builder::build are distinct.
        for owner, name in QUALIFIED.findall(body):
            if name in hooks or (owner.islower() and name in functions):
                return True
        return any(not entries.isdisjoint(re.findall(r'\w+', names)) for names in IMPORT.findall(body))

    targets = set()
    filters = []
    for pkg in packages:
        name = pkg['name']
        units = []
        for prefix, body in sources[name]:
            if not relevant(body):
                continue
            # Keep tests owned by this file, including its inline modules and
            # separate test modules. Sibling production modules select themselves.
            modules = re.findall(r'^(?:pub(?:\([^)]*\))? )?mod (\w+) \{', body, re.M)
            modules += re.findall(r'#\[cfg\(test\)\]\s*mod (\w+);', body)
            units.extend(prefix + mod + '::' for mod in modules)
            if re.search(r'^#\[test\]', body, re.M) or not modules:
                units.append(prefix + '[^:]+$')
        if units:
            pattern = '|'.join(sorted(set(units)))
            filters.append(f'(package(={name}) and kind(lib) and test(/^({pattern})/))')

        for target in pkg['targets']:
            if target['kind'] != ['test'] or not target['test']:
                continue
            if not enabled[name].issuperset(target.get('required-features', [])):
                continue
            root = Path(target['src_path'])
            if not enabled[name].issuperset(CRATE_FEATURE.findall(source(root))):
                continue
            # The shared equivalence driver also tests operator syntax, where
            # the call to the dispatched Rust function is implicit.
            if any(relevant(body) or re.search(r'^\s*mod simd_equiv;', body, re.M)
                   for _, body in module_sources(root)):
                binary = target['name']
                targets.add('--test=' + binary)
                filters.append(f'(package(={name}) and binary(={binary}) and kind(test))')

    if not filters:
        raise SystemExit('scalar lane: no dispatch tests selected')
    return ['--lib', *sorted(targets), '-E', ' or '.join(filters)]


if __name__ == '__main__':
    resolved, *names = sys.argv[1:]
    enabled = {name: set(feats.split(',')) for name, feats in
               re.findall(r'^scalar lane: (\S+) \S+ \[([^\]]*)\]$', resolved, re.M)}
    packages = [p for p in json.load(sys.stdin)['packages'] if p['name'] in names]
    print(*select(packages, enabled), sep='\n')
