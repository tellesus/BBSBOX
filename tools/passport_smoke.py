# SPDX-License-Identifier: AGPL-3.0-or-later
"""Carry a Deepwell delver between two development nodes with a Game Passport.

Node A's player writes a signed passport through the game API. Node B's operator inspects and
imports the file while node B is stopped, then the player on B sees the arriving copy while the
original keeps playing on A.
"""
import argparse
import http.cookiejar
import json
import os
from pathlib import Path
import re
import socket
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
PASSWORD = 'local passport test passphrase'
FLAGS = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0


class Node:
    def __init__(self, binary, directory, name):
        with socket.socket() as reserve:
            reserve.bind(('127.0.0.1', 0))
            port = reserve.getsockname()[1]
        self.binary = binary
        self.core = f'https://127.0.0.1:{port}'
        self.game = f'https://localhost:{port}'
        configuration = directory/'configuration'
        configuration.mkdir(mode=0o700, parents=True)
        data = directory/'data'
        data.mkdir(mode=0o700)
        self.config = configuration/'node.json'
        self.config.write_text(json.dumps(dict(
            format='bbsbox.node-config/v1', name=name, bind=f'127.0.0.1:{port}',
            origin=self.core, game_origin=self.game, database=str(data/'node.sqlite'),
            certificate=str(configuration/'tls/server.pem'),
            certificate_key=str(configuration/'tls/server-key.pem'),
        )), encoding='utf-8')
        command = [str(binary), '--config', str(self.config)]
        self.command = command
        initialized = subprocess.run([*command, '--initialize'], check=True, capture_output=True, creationflags=FLAGS)
        self.node = json.loads(initialized.stdout)['node_id']
        subprocess.run([*command, '--bootstrap-sysop', 'operator'], input=(PASSWORD+'\n').encode(),
                       check=True, capture_output=True, creationflags=FLAGS)
        subprocess.run([sys.executable, str(ROOT/'spikes/m00/tools/init_tls.py'), '--state', str(configuration)],
                       check=True, capture_output=True, creationflags=FLAGS)
        (configuration/'installation.json').write_text(json.dumps(dict(
            format='bbsbox.development-install/v1', node_id=self.node)), encoding='utf-8')
        self.context = ssl.create_default_context(cafile=str(configuration/'tls/ca.pem'))
        self.process = None

    def start(self):
        self.process = subprocess.Popen(self.command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=FLAGS)
        probe = self.client()
        for _ in range(160):
            if self.process.poll() is not None:
                raise RuntimeError(self.process.communicate()[1].decode(errors='replace')[:1000])
            try:
                with probe.request(self.core, '/api/v1/node') as response:
                    if json.load(response)['status'] == 'ready':
                        return
            except urllib.error.URLError:
                time.sleep(.05)
        raise AssertionError('The development node did not start')

    def stop(self):
        if self.process and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.communicate(timeout=12)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.communicate()
        self.process = None

    def operator(self, *arguments, accept=True):
        result = subprocess.run([str(self.binary), *map(str, arguments)], capture_output=True,
                                creationflags=FLAGS, timeout=30)
        if accept:
            assert result.returncode == 0, result.stderr.decode(errors='replace')
            return json.loads(result.stdout)
        assert result.returncode != 0, result.stdout
        return result.stderr.decode(errors='replace')

    def client(self):
        return Client(self)


class Client:
    def __init__(self, node):
        self.node = node
        self.bearer = None
        self.opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=node.context),
            urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))

    def request(self, origin, path, value=None, headers=None):
        headers = dict(headers or {})
        data = None
        if value is not None:
            headers.setdefault('Origin', origin)
            if origin == self.node.core:
                headers['Content-Type'] = 'application/x-www-form-urlencoded'
                data = urllib.parse.urlencode(value).encode()
            else:
                headers['Content-Type'] = 'application/json'
                data = json.dumps(value).encode()
        if self.bearer and origin == self.node.game:
            headers['Authorization'] = 'Bearer '+self.bearer
        return self.opener.open(urllib.request.Request(origin+path, data=data, headers=headers), timeout=6)

    def csrf(self, path):
        with self.request(self.node.core, path) as response:
            return re.search(rb'name="csrf" value="([0-9a-f]{64})"', response.read()).group(1).decode()

    def login(self, name):
        with self.request(self.node.core, '/login/', dict(username=name, password=PASSWORD)) as response:
            assert response.geturl() == self.node.core+'/account/'

    def create_member(self, username):
        csrf = self.csrf('/settings/accounts/')
        with self.request(self.node.core, '/settings/accounts/', dict(username=username, password=PASSWORD, csrf=csrf, role='member')) as response:
            assert response.status == 201

    def enter(self):
        with self.request(self.node.core, '/games/', dict(csrf=self.csrf('/games/'))) as response:
            ticket = urllib.parse.parse_qs(urllib.parse.urlsplit(response.geturl()).fragment)['ticket'][0]
        with self.request(self.node.game, '/game/v1/exchange', dict(ticket=ticket)) as response:
            opened = json.load(response)
        self.bearer = opened['session']
        return opened['state']

    def play(self, action, arg=None):
        move = dict(command=os.urandom(16).hex(), action=action)
        if arg is not None:
            move['arg'] = arg
        with self.request(self.node.game, '/game/v1/play', move) as response:
            return json.load(response)


def run(binary, directory):
    a = Node(binary, directory/'a', 'Riverside BBS')
    b = Node(binary, directory/'b', 'Hilltop BBS')
    a.start()
    try:
        mara = a.client()
        mara.login('operator')
        mara.create_member('mara')
        mara = a.client()
        mara.login('mara')
        state = mara.enter()
        assert state['you']['place'] == 'town'
        state = mara.play('name', 'Mara')
        assert state['you']['name'] == 'Mara'
        state = mara.play('descend')
        assert state['you']['place'] == 'well'
        try:
            mara.play('descend')
            raise AssertionError('descend in the well should be refused')
        except urllib.error.HTTPError as error:
            assert error.code == 409 and 'Climb back to town' in json.load(error)['message']
        try:
            with mara.request(a.game, '/game/v1/passport', {}):
                raise AssertionError('a passport needs town')
        except urllib.error.HTTPError as error:
            assert error.code == 409
        mara.play('climb')
        with mara.request(a.game, '/game/v1/passport', {}) as response:
            passport = json.load(response)
        assert passport['format'] == 'bbsbox.game-passport/v1' and passport['issuer'] == a.node
        assert json.loads(passport['snapshot'])['name'] == 'Mara'
    finally:
        a.stop()
    path = directory/'mara.passport.json'
    path.write_text(json.dumps(passport), encoding='utf-8')
    forged = dict(passport, snapshot=passport['snapshot'].replace('"Mara"', '"Mallory"'))
    forged_path = directory/'forged.passport.json'
    forged_path.write_text(json.dumps(forged), encoding='utf-8')

    # Node A refuses to import its own passport; node B inspects, refuses a forgery, then accepts.
    assert 'issued by this node' in a.operator('game-passport-import', '--config', a.config, path, 'operator', accept=False)
    b.start()
    try:
        helper = b.client()
        helper.login('operator')
        helper.create_member('mara')
        assert 'Stop the node first' in b.operator('game-passport-inspect', '--config', b.config, path, accept=False)
    finally:
        b.stop()
    inspected = b.operator('game-passport-inspect', '--config', b.config, path)
    assert inspected['signature'] == 'valid' and inspected['issuer'] == a.node
    assert inspected['character'].startswith('Mara · level 1')
    assert 'signature' in b.operator('game-passport-import', '--config', b.config, forged_path, 'mara', accept=False)
    accepted = b.operator('game-passport-import', '--config', b.config, path, 'mara')
    assert accepted['state'] == 'accepted' and accepted['username'] == 'mara'
    again = b.operator('game-passport-import', '--config', b.config, path, 'mara')
    assert again['state'] == 'accepted'
    assert 'Another account' in b.operator('game-passport-import', '--config', b.config, path, 'operator', accept=False)
    b.start()
    try:
        visitor = b.client()
        visitor.login('mara')
        state = visitor.enter()
        assert state['you']['name'] == 'Mara' and len(state['you']['origins']) == 1
        assert state['you']['origins'][0].startswith(a.node + ':')
        assert any('Game Passport' in item['text'] for item in state['news'])
    finally:
        b.stop()
    a.start()
    try:
        home = a.client()
        home.login('mara')
        assert home.enter()['you']['name'] == 'Mara'
    finally:
        a.stop()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=ROOT/('target/debug/bbsbox-node.exe' if os.name == 'nt' else 'target/debug/bbsbox-node'))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='bbsbox-passport-') as state:
        run(args.binary.resolve(), Path(state).resolve())
    print('PASS: Game Passport carried a delver between two nodes as an operator-approved copy')


if __name__ == '__main__':
    main()
