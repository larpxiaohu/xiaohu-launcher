"""Makes the `.words` files of the replacement shaders (shaders/replace/README.md, "Builds with list words").

For each source that declares XIAOHU_TABLE_LISTS it compiles the probe form (XIAOHU_WORD_PROBE: the view
tables' offsets are marks, so the compiler works out every entry read at a fixed place), reads the entries
out of the disassembly and puts their words into dwords the console layout leaves empty.

The interface (which dword holds what) comes from the lines "shader replaced" of a game log.

    python scripts/list_words.py --log <game log> --dxc <dxc.exe> [--jobs 3] [--check] [hash ...]

--check compiles the words form and counts the reads of the lists left in both forms.
"""
import argparse
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'shaders', 'replace')
PROFILE = {'compute': 'cs_6_6', 'pixel': 'ps_6_6', 'mesh': 'ms_6_6', 'vertex': 'vs_6_6'}
MARK = 0x02000000            # XW_ASKED of table 0, and the span of a table (list_words.hlsli)
# The most rows of root constants. A draw stage keeps the rows it has: its two stages and the layer's own
# parameters share one root signature of 64 dwords. A compute stage may grow to the translator's cap.
COMPUTE_ROWS = 6


def interfaces(log):
    out = {}
    pat = re.compile(r'shader replaced hash="(\w+)" stage="(\w+)".*?user data b0 space0 (\d+) dwords '
                     r'\[dword:root parameter/type/dword ([^\]]*)\]')
    for line in open(log, encoding='utf-8', errors='replace'):
        m = pat.search(line)
        if m:
            user = [re.match(r'(\d+):(\d+)/(\w+)(?:\((\d+)\))?/(\d+)', u).groups() for u in m[4].split()]
            out[(m[1], m[2])] = (int(m[3]), user)
    return out


def disassembly(a, name, defines, keep=None):
    source = os.path.join(ROOT, name + '.hlsl')
    text = open(source, encoding='utf-8').read()
    fd, out = tempfile.mkstemp(suffix='.dxil', dir=a.tmp)
    os.close(fd)
    try:
        cmd = [a.dxc, '-nologo', '-T', PROFILE[name.split('.')[1]], '-E', 'main', '-HV', '2021', '-O3',
               '-Qstrip_reflect', '-Qstrip_debug', '-DXIAOHU_VIEW_HEAP_SIZE=1000000u']
        if any(line.strip() == '// xiaohu-dxc: -Gis' for line in text.splitlines()):
            cmd.append('-Gis')
        run = subprocess.run(cmd + defines + [source, '-Fo', out], capture_output=True, text=True)
        if run.returncode:
            raise RuntimeError(name + ':\n' + run.stderr[:1500])
        if keep:
            with open(out, 'rb') as f, open(keep, 'wb') as g:
                g.write(f.read())
        return subprocess.run([a.dxc, '-dumpbin', out], capture_output=True, text=True).stdout
    finally:
        os.remove(out)


def reads(ll):
    """The reads of the lists (t252): (constant byte or None, dwords read, block number), in order."""
    annotated, lists, out, block = {}, set(), [], 0
    for line in ll.splitlines():
        if re.match(r'; <label>:|^\d+:', line):
            block += 1
        m = re.match(r'\s*(%\S+) = .*@dx\.op\.createHandleFromBinding\(i32 217, %dx\.types\.ResBind \{ '
                     r'i32 252, i32 252, i32 1, i8 0 \}', line)
        if m:
            lists.add(m[1])
        m = re.match(r'\s*(%\S+) = .*@dx\.op\.annotateHandle\(i32 216, %dx\.types\.Handle (%\S+?),', line)
        if m:
            annotated[m[1]] = m[2]
        m = re.search(r'@dx\.op\.rawBufferLoad\.\w+\(i32 139, %dx\.types\.Handle (%\S+?), i32 (\S+?), i32 undef, '
                      r'i8 (\d+)', line)
        if m and annotated.get(m[1]) in lists:
            at = int(m[2]) if re.match(r'-?\d+$', m[2]) else None
            out.append((at, bin(int(m[3])).count('1'), block))
    return out


def loops(ll):
    """The numbers of the blocks inside a loop, by the branches back (block order of the listing)."""
    order, block, name = {'0': 0}, 0, '0'
    edges = []
    for line in ll.splitlines():
        m = re.match(r'; <label>:(\d+)', line)
        if m:
            block += 1
            order[m[1]] = block
        if line.startswith('  br ') or line.startswith('  switch ') or 'label %' in line:
            edges += [(block, t) for t in re.findall(r'label %(\d+)', line)]
    inside = set()
    for a, t in edges:
        if order.get(t, 1 << 30) <= a:
            inside.update(range(order[t], a + 1))
    return inside


def one(a, name, dwords, user):
    stage = name.split('.')[1]
    zero = [int(u[0]) for u in user if u[2] == 'Other' and u[3] == '266']
    if stage != 'compute' and not zero:
        return name, None, 'no zero in the interface'
    tables = [(int(u[0]), int(u[1])) for u in user if u[2] == 'Table']
    rows = dwords // 4

    def defines(rows, words, *more):
        d = ['-DXIAOHU_LIST_WORDS=%du' % rows,
             '-DXIAOHU_WORD_TABLES=' + ''.join('T(%du,%du)' % t for t in tables),
             '-DXIAOHU_WORD_LIST=' + ''.join('W(%du,%du,%du)' % w for w in words), *more]
        return d + ['-DXIAOHU_WORD_ZERO=%du' % z for z in zero]

    ll = disassembly(a, name, defines(rows, [], '-DXIAOHU_WORD_PROBE=1'))
    seen, inside = {}, loops(ll)
    computed = 0
    for n, (at, count, block) in enumerate(reads(ll)):
        if at is None:
            computed += 1
            continue
        for k in range(count):
            table, byte = (at + 4 * k) // MARK - 1, (at + 4 * k) % MARK
            if table not in [t[1] for t in tables] or byte % 4:
                return name, None, 'a read at %#x is no entry of a table' % at
            s = seen.setdefault((table, byte // 4), [0, block, n])
            s[0] += 4 if block in inside else 1
    # The entries read most, then the ones read first.
    order = sorted(seen, key=lambda e: (-seen[e][0], seen[e][2]))
    taken = {int(u[0]) for u in user}
    most = COMPUTE_ROWS * 4 if stage == 'compute' else dwords
    free = [i for i in range(max(most, dwords)) if i not in taken]
    words = [(i, t, e) for i, (t, e) in zip(free, sorted(order[:len(free)], key=lambda e: seen[e][2]))]
    if not words:
        return name, None, 'no entry at a fixed place'
    used = {w[1] for w in words}
    rows = max(rows, max(w[0] for w in words) // 4 + 1)
    # A sampler table's dword is no mark: its bytes pick a sampler. Only the tables with entries read are.
    tables = [t for t in tables if t[1] in {e[0] for e in seen}]
    note = '%d of %d entries, %d reads at computed places' % (len(words), len(seen), computed)
    if a.check:
        keep = os.path.join(a.keep, name + '.dxil') if a.keep else None
        after = disassembly(a, name, defines(rows, words), keep)
        left = reads(after)
        before = reads(disassembly(a, name, []))
        note += '; reads of the lists %d -> %d (%d in loops -> %d)' % (
            len(before), len(left), sum(b in loops(ll) for _, _, b in reads(ll)),
            sum(b in loops(after) for _, _, b in left))
        marks = [m for m in re.findall(r'i32 (\d+)', after) if int(m) >= MARK and any(
            int(m) in (0x10000000 * (t[1] + 1), MARK * (t[1] + 1)) for t in tables)]
        note += '; marks left %d; selects %d -> %d' % (
            len(marks), ll.count(' = select '), after.count(' = select '))
    text = '# Made by scripts/list_words.py: %s.\n' % note.split(';')[0]
    text += 'rows %d\n' % rows + ''.join('zero %d\n' % z for z in zero)
    text += ''.join('table %d %d\n' % t for t in tables) + ''.join('word %d %d %d\n' % w for w in words)
    assert used <= {t[1] for t in tables}
    return name, text, note


def main():
    p = argparse.ArgumentParser()
    p.add_argument('--log', required=True)
    p.add_argument('--dxc', required=True)
    p.add_argument('--jobs', type=int, default=3)
    p.add_argument('--check', action='store_true')
    p.add_argument('--keep', help='with --check: a folder for the compiled words forms')
    p.add_argument('--tmp', help='a folder for the compiler (default: the system one)')
    p.add_argument('only', nargs='*')
    a = p.parse_args()
    known = interfaces(a.log)
    names = []
    for f in sorted(os.listdir(ROOT)):
        if not f.endswith('.hlsl') or (a.only and f.split('.')[0] not in a.only):
            continue
        text = open(os.path.join(ROOT, f), encoding='utf-8').read()
        for inc in re.findall(r'#include "([^"]+)"', text):
            if inc != 'list_words.hlsli' and os.path.exists(os.path.join(ROOT, inc)):
                text += open(os.path.join(ROOT, inc), encoding='utf-8').read()
        name = f[:-5]
        if 'XIAOHU_TABLE_LISTS(' not in text:
            continue
        if tuple(name.split('.')) not in known:
            print(name, 'is not in the log')
            continue
        names.append(name)

    def job(name):
        try:
            return one(a, name, *known[tuple(name.split('.'))])
        except Exception as e:  # one source that does not compile leaves the others
            return name, None, str(e)

    with ThreadPoolExecutor(a.jobs) as pool:
        for name, text, note in pool.map(job, names):
            print(name, '-' if text is None else 'words', note)
            sys.stdout.flush()
            if text is not None:
                with open(os.path.join(ROOT, name + '.words'), 'w', newline='\n', encoding='utf-8') as f:
                    f.write(text)


if __name__ == '__main__':
    main()
