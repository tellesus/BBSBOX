# SPDX-License-Identifier: AGPL-3.0-or-later
"""Static documentation checks: local Markdown links, ROADMAP/brief agreement and license texts."""
from pathlib import Path
import re
import sys
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
SKIP = {'target', 'node_modules', '.git', '.state'}


def read(path):
    return path.read_text(encoding='utf-8')


def anchors(text):
    return {re.sub(r'[^\w\- ]', '', h.strip().lower()).replace(' ', '-') for h in re.findall(r'^#+\s+(.+)$', text, re.M)}


def validate():
    errors = []
    documents = [p for p in ROOT.rglob('*.md') if not SKIP & set(p.relative_to(ROOT).parts)]
    links = 0
    for path in documents:
        for match in re.finditer(r'\[[^\]\n]*\]\(([^)\n]+)\)', read(path)):
            target = match.group(1).strip('<>')
            url = urlsplit(target)
            if url.scheme or target.startswith('//'):
                continue
            dest = (path.parent / unquote(url.path)).resolve() if url.path else path
            links += 1
            where = path.relative_to(ROOT)
            if not dest.exists():
                errors.append(f'{where}: broken link {target}')
            elif url.fragment and dest.suffix == '.md' and unquote(url.fragment) not in anchors(read(dest)):
                errors.append(f'{where}: unknown fragment {target}')

    # The ROADMAP dependency table and each brief's **Prerequisites:** line must agree.
    roadmap = read(ROOT / 'ROADMAP.md')
    rows = re.findall(r'^\| \[(M\d{2})\]\([^)]+\)[^|]*\|([^|]*)\|', roadmap, re.M)
    briefs = {p.name[:3]: p for p in (ROOT / 'docs/development/modules').glob('M*.md')}
    if {mid for mid, _ in rows} != set(briefs):
        errors.append('ROADMAP module table must list every M brief exactly once')
    for mid, deps in rows:
        if mid not in briefs:
            continue
        pre = re.search(r'\*\*Prerequisites:\*\*([^\n]+)', read(briefs[mid]))
        brief_deps = set(re.findall(r'\bM\d{2}\b', pre.group(1))) if pre else set()
        if set(re.findall(r'\bM\d{2}\b', deps)) != brief_deps:
            errors.append(f'{mid}: ROADMAP dependencies differ from the brief prerequisites')

    for name, title in [('AGPL-3.0-or-later', 'GNU AFFERO GENERAL PUBLIC LICENSE'), ('CC-BY-SA-4.0', 'Attribution-ShareAlike 4.0 International')]:
        path = ROOT / f'LICENSES/{name}.txt'
        if not (path.is_file() and title in read(path)):
            errors.append(f'Missing/mismatched license text {name}')

    if errors:
        print('\n'.join('ERROR: ' + error for error in errors))
        return 1
    print(f'PASS: {len(documents)} Markdown files; {links} local links; {len(rows)} ROADMAP modules agree with their briefs; license texts.')
    print('Static document checks only. No application, device or runtime tests executed.')
    return 0


if __name__ == '__main__':
    sys.exit(validate())
