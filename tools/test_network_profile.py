# SPDX-License-Identifier: AGPL-3.0-or-later
import copy
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]/'deploy'))
import network_profile as network


class ProfileTests(unittest.TestCase):
    def setUp(self):
        self.profile = json.loads((Path(__file__).resolve().parents[1]/'deploy/network.example.json').read_text(encoding='utf-8'))

    def test_rejects_public_default_overlapping_and_injected_network_configuration(self):
        for addresses in [
            ['0.0.0.0/0'], ['8.8.8.8/24'], ['198.51.100.1/24'], ['2001:db8::1/64'],
            ['127.0.0.1/8'], ['fe80::1/64'], ['192.168.50.0/24'], ['192.168.50.255/24'],
            ['192.168.50.1/32'], ['192.168.50.1/24', '192.168.51.1/24'],
        ]:
            profile = copy.deepcopy(self.profile); profile['interfaces'][0]['addresses'] = addresses
            with self.subTest(addresses=addresses), self.assertRaises(ValueError): network.render(profile)
        for name in ['lo', '*', 'eth0" accept', 'eth0\n', '../eth0', 'x'*16]:
            profile = copy.deepcopy(self.profile); profile['interfaces'][0]['name'] = name
            with self.subTest(name=name), self.assertRaises(ValueError): network.render(profile)
        for subnet in ['192.168.50.2/24', 'fd42:bb50::2/64']:
            profile = copy.deepcopy(self.profile)
            profile['interfaces'].append(dict(name='peer0', role='peer', addresses=[subnet]))
            with self.assertRaises(ValueError): network.render(profile)

    def test_welcome_port_redirects_plain_http_on_client_interfaces_only(self):
        self.assertNotIn('nat', network.render(self.profile)['bbsbox.nft'])
        profile = copy.deepcopy(self.profile); profile['welcome_port'] = 8080
        profile['interfaces'].append(dict(name='peer0', role='peer', addresses=['10.9.0.1/24']))
        files = network.render(profile); rules = files['bbsbox.nft']
        self.assertIn('type nat hook prerouting priority dstnat; policy accept;', rules)
        self.assertIn('iifname "bbs-client" ip saddr 192.168.50.0/24 ip daddr 192.168.50.1 tcp dport 80 redirect to :8080', rules)
        self.assertIn('iifname "bbs-client" ip6 saddr fd42:bb50::/64 ip6 daddr fd42:bb50::1 tcp dport 80 redirect to :8080', rules)
        self.assertIn('iifname "bbs-client" ip saddr 192.168.50.0/24 ip daddr 192.168.50.1 tcp dport 8080 accept', rules)
        self.assertNotIn('"peer0" ip saddr 10.9.0.0/24 ip daddr 10.9.0.1 tcp dport 8080', rules)
        self.assertNotIn('"peer0" ip saddr 10.9.0.0/24 ip daddr 10.9.0.1 tcp dport 80 ', rules)
        self.assertEqual(json.loads(files['origins.json'])['welcome'], dict(port=8080, directory='/opt/bbsbox/enrollment'))
        for value in [80, 8443, True, '8080', 70000]:
            profile['welcome_port'] = value
            with self.subTest(value=value), self.assertRaises(ValueError): network.render(profile)

    def test_unknown_roles_fields_and_nonlocal_names_fail_before_output_creation(self):
        for key, value in [('hostname', 'example.com'), ('https_port', True), ('https_port', 443), ('interfaces', [])]:
            profile = copy.deepcopy(self.profile); profile[key] = value
            with self.subTest(key=key), self.assertRaises(ValueError): network.render(profile)
        profile = copy.deepcopy(self.profile); profile['interfaces'][0]['role'] = 'wan'
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)/'invalid'
            with self.assertRaises(ValueError): network.prepare(profile, output)
            self.assertFalse(output.exists())
        self.profile['upstream_dns'] = '8.8.8.8'
        with self.assertRaises(ValueError): network.render(self.profile)

    def test_preparation_keeps_existing_files_and_does_not_activate_anything(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)/'prepared'
            names = network.prepare(self.profile, output)
            saved = {name:(output/name).read_bytes() for name in names}
            with self.assertRaises(FileExistsError): network.prepare(self.profile, output)
            self.assertEqual(saved, {name:(output/name).read_bytes() for name in names})
            origins = json.loads(saved['origins.json'])
            self.assertEqual(origins['additional_origins'], ['https://192.168.50.1:8443', 'https://[fd42:bb50::1]:8443'])
            self.assertNotIn('game_origin', origins)

    def test_optional_game_alias_uses_the_same_local_addresses_without_becoming_a_core_origin(self):
        self.profile['prepare_game_host'] = True
        files = network.render(self.profile)
        game = 'bbsbox-game-0123456789abcdef.home.arpa'
        origins = json.loads(files['origins.json'])
        self.assertEqual(origins.pop('game_origin'), f'https://{game}:8443')
        self.assertIn(f'host-record={game},192.168.50.1\n', files['dnsmasq.conf'])
        self.assertIn(f'host-record={game},fd42:bb50::1\n', files['dnsmasq.conf'])
        self.profile['prepare_game_host'] = False
        base = network.render(self.profile)
        self.assertEqual(origins, json.loads(base['origins.json']))
        self.assertEqual(files['bbsbox.nft'], base['bbsbox.nft'])
        self.assertNotIn(game, base['dnsmasq.conf'])
        for invalid in (1, 'true', 'other.example', None):
            self.profile['prepare_game_host'] = invalid
            with self.assertRaises(ValueError): network.render(self.profile)


if __name__ == '__main__': unittest.main()
