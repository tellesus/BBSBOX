# SPDX-License-Identifier: AGPL-3.0-or-later
"""Two real nodes exchange shared-board posts live over HTTPS.

Creates two disposable nodes ("Library" and "Laundromat") on loopback, each with its own
development CA, pins them to each other, selects one shared board, posts on both, then serves
both with peer links and waits until each node holds both posts. Nothing outside the chosen
state folder changes; your own demo node is not touched.

    python tools/peer_demo.py                # build first: cargo build -p bbsbox-node-runtime
    python tools/peer_demo.py --keep         # leave both nodes running until Ctrl+C
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
EXE = '.exe' if os.name == 'nt' else ''
FLAGS = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0


def free_port():
    with socket.socket() as probe:
        probe.bind(('127.0.0.1', 0))
        return probe.getsockname()[1]


class Node:
    def __init__(self, binary, state, name, port):
        self.binary, self.name, self.port = binary, name, port
        self.root = state / name.lower()
        self.root.mkdir()
        self.origin = f'https://localhost:{port}'
        self.config_path = self.root / 'node.json'
        self.config = dict(format='bbsbox.node-config/v1', name=name, bind=f'127.0.0.1:{port}',
                           origin=self.origin, additional_origins=[f'https://127.0.0.1:{port}'],
                           database=str(self.root / 'node.sqlite'),
                           certificate=str(self.root / 'tls/server.pem'),
                           certificate_key=str(self.root / 'tls/server-key.pem'))
        self.save()
        self.process = None

    def save(self):
        self.config_path.write_text(json.dumps(self.config, indent=2), encoding='utf-8')

    def cli(self, *arguments, stdin=None):
        result = subprocess.run([str(self.binary), *arguments], input=stdin, capture_output=True,
                                timeout=60, creationflags=FLAGS)
        if result.returncode:
            raise RuntimeError(f'{self.name}: {" ".join(arguments[:1])} failed: '
                               + result.stderr.decode(errors='replace')[-1500:])
        return json.loads(result.stdout)

    def run(self, command, *rest):
        return self.cli(command, '--config', str(self.config_path), *rest)

    def setup(self):
        self.cli('--config', str(self.config_path), '--initialize')
        self.cli('--config', str(self.config_path), '--bootstrap-sysop', 'operator',
                 stdin=b'demo password for a disposable node\n')
        subprocess.run([sys.executable, str(ROOT / 'spikes/m00/tools/init_tls.py'),
                        '--state', str(self.root)], check=True, capture_output=True)

    def start(self):
        self.log = open(self.root / 'node.log', 'wb')
        self.process = subprocess.Popen(
            [str(self.binary), '--config', str(self.config_path)], stdout=self.log,
            stderr=subprocess.STDOUT, creationflags=FLAGS, start_new_session=os.name == 'posix')

    def stop(self):
        if self.process and self.process.poll() is None:
            if os.name == 'posix':
                self.process.terminate()
            else:
                self.process.kill()
            try:
                self.process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        self.process = None
        if getattr(self, 'log', None):
            self.log.close()

    def output(self):
        path = self.root / 'node.log'
        return path.read_text(encoding='utf-8', errors='replace') if path.exists() else ''


def exchanged(node):
    return any(line.startswith('Peer ') and ': exchanged ' in line for line in node.output().splitlines())


def wait_for(condition, *nodes, seconds=60):
    deadline = time.time() + seconds
    while not condition():
        if time.time() > deadline or any(n.process.poll() is not None for n in nodes):
            raise RuntimeError('Nodes did not exchange in time.\n' + '\n'.join(n.output() for n in nodes))
        time.sleep(.5)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--binary', type=Path, default=ROOT / f'target/debug/bbsbox-node{EXE}')
    parser.add_argument('--state', type=Path, help='keep demo state here (default: a temporary folder)')
    parser.add_argument('--interval', type=int, default=5, help='seconds between exchanges (default 5)')
    parser.add_argument('--keep', action='store_true', help='leave both nodes running until Ctrl+C')
    args = parser.parse_args()
    if not args.binary.is_file():
        parser.error(f'{args.binary} not found; run: cargo build -p bbsbox-node-runtime')
    for key in ('HTTPS_PROXY', 'https_proxy', 'HTTP_PROXY', 'http_proxy'):
        os.environ.pop(key, None)
    temporary = None
    if args.state:
        args.state.mkdir(parents=True, exist_ok=False)
        state = args.state.resolve()
    else:
        temporary = tempfile.mkdtemp(prefix='bbsbox-peers-')
        state = Path(temporary).resolve()
    a = Node(args.binary, state, 'Library', free_port())
    b = Node(args.binary, state, 'Laundromat', free_port())
    try:
        print(f'1. Creating two nodes in {state}')
        a.setup()
        b.setup()
        id_a, id_b = a.run('sync-identity'), b.run('sync-identity')
        print(f'   Library    {a.origin}  fingerprint {id_a["fingerprint"]}')
        print(f'   Laundromat {b.origin}  fingerprint {id_b["fingerprint"]}')
        print('2. Pinning each node to the other (operators compare fingerprints first)')
        a.run('sync-peer-add', id_b['public_key'], id_b['fingerprint'], 'Laundromat')
        b.run('sync-peer-add', id_a['public_key'], id_a['fingerprint'], 'Library')
        print('3. Library creates a shared board; both nodes select it for each other')
        resource = a.run('shared-board-create', 'operator', 'commons', 'Neighborhood commons')['resource']
        a.run('sync-subscribe', id_b['node'], resource)
        b.run('sync-subscribe', id_a['node'], resource)
        print(f'   board {resource}')
        print('4. Library posts a thread')
        a.run('shared-board-post', 'operator', resource, 'Lost cat', 'Grey tabby seen near the library.')
        print('5. Serving both nodes with peer links over HTTPS')
        for node, other, ident in ((a, b, id_b), (b, a, id_a)):
            node.config['peers'] = [dict(node=ident['node'], url=other.origin,
                                         ca=str(other.root / 'tls/ca.pem'),
                                         interval_seconds=args.interval)]
            node.save()
        # The board reaches Laundromat over the first exchange; it can then post to it.
        a.start()
        b.start()
        wait_for(lambda: exchanged(a) and exchanged(b), a, b)
        print('   Laundromat received the board and the first thread over HTTPS')
        print('6. Laundromat goes offline, posts its own thread, comes back')
        b.stop()
        b.run('shared-board-post', 'operator', resource, 'Found her', 'She is asleep on the dryers.')
        b.start()
        wait_for(lambda: exchanged(b), a, b)
        print('   Library received the Laundromat thread over HTTPS')
        if args.keep:
            print(f'\nBoth nodes are running: {a.origin} and {b.origin}. Logs: {a.root/"node.log"}, {b.root/"node.log"}')
            print('Press Ctrl+C to stop.')
            try:
                while a.process.poll() is None and b.process.poll() is None:
                    time.sleep(1)
            except KeyboardInterrupt:
                pass
        a.stop()
        b.stop()
        print('7. Checking each node\'s copy of the board')
        for node in (a, b):
            posts = node.run('shared-board-posts', resource)['posts']
            titles = [p['title'] for p in posts]
            print(f'   {node.name:<10} {titles}')
            assert titles == ['Lost cat', 'Found her'], titles
            contact = [p for p in node.run('sync-peers')['peers']][0]['last_contact']
            assert contact and not contact['outcome'].startswith('failed'), contact
        print('\nLog excerpts:')
        for node in (a, b):
            for line in node.output().splitlines():
                if line.startswith('Peer '):
                    print(f'   {node.name}: {line}')
        print('\nPASS: two running nodes exchanged posts both ways over HTTPS.')
    finally:
        a.stop()
        b.stop()
        if temporary and not args.keep:
            shutil.rmtree(temporary, ignore_errors=True)


if __name__ == '__main__':
    main()
