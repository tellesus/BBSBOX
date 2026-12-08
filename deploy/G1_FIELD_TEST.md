# G1 field test: first run on real hardware

A checklist for the first physical BBSBOX run: one reused amd64 computer, one isolated Wi-Fi router, one Android phone (Chrome) and one iPhone (Safari). It uses the development install from [deploy/README.md](README.md) because it needs no release signing authority. Repeat it with the signed installer (`install_release.py`) once a signed candidate exists.

Fill in the results sheet at the end as you go. A "No" with a one-line note is more useful than a skipped step.

## Known gaps found in the software rehearsal (2026-12-07)

Read these before starting, because they shape the steps below.

1. **Phones get the CA from a plain-HTTP welcome page.** Set `"welcome_port": 8080` in the network profile. The node then serves only the connection card and `ca.pem` over HTTP, and the firewall redirects port 80 to it on client interfaces, so a phone can open `http://192.168.50.1/` with no certificate warning. Compare the fingerprint on that page with the printed card before trusting it.
2. **Network preparation only works on an inactive OS tree.** `configure_network.py` refuses the running root. On a physical machine, boot a Debian live USB, mount the installed disk and run it against that mount (step 4).
3. **Phones with mobile data may send DNS over cellular.** On a Wi-Fi network with no internet, Android and iOS often keep mobile data as the default route, so the `home.arpa` name fails while the IP address works. Test both, then repeat with mobile data off.
4. **iOS needs two steps to trust a CA:** install the profile, then turn on full trust under Settings > General > About > Certificate Trust Settings. The connection card now says this. Some iOS 18 devices did not list private roots there at all ([Apple forum thread](https://developer.apple.com/forums/thread/764673)).
5. **Android only installs CA certificates from Settings** (Security > Encryption & credentials > Install a certificate > CA certificate), not by tapping the downloaded file. Chrome on Android does trust user-installed CAs.

## Equipment

| Item | Record |
| --- | --- |
| Node computer (make/model, CPU, RAM, disk) | |
| Debian version (`cat /etc/debian_version`) and kernel | |
| Router/AP make, model and firmware | |
| SSID used | |
| Android phone model, Android version, Chrome version | |
| iPhone model, iOS version | |

## Steps

### 1. Build the payload (any Linux or WSL machine with the repo)

```sh
cargo build --release --locked -p bbsbox-node-runtime
python3 tools/runtime_bundle.py prepare --binary target/release/bbsbox-node --output work/runtime-bundle
python3 tools/runtime_bundle.py check work/runtime-bundle
```

Copy `work/runtime-bundle` and a checkout of the same commit to a USB stick.

### 2. Prepare Debian 13 on the node computer

Install Debian 13 amd64 with networking, then install the dependencies while still online:

```sh
sudo apt-get install -y --no-install-recommends python3 openssl passwd systemd systemd-sysv libgcc-s1 nftables dnsmasq-base iproute2
```

Note the wired or Wi-Fi interface that will face the router (`ip -br link`). Unplug the internet connection now.

### 3. First install (loopback only)

```sh
sudo python3 deploy/install_development.py --bundle /media/usb/runtime-bundle --name "Your BBS name" --development --enable
sudo -u bbsbox /opt/bbsbox/current/bbsbox-node --config /etc/bbsbox/node.json --bootstrap-sysop yourname
```

The second command reads the SysOp password from standard input. Record the node ID and CA fingerprint the installer prints.

### 4. Network preparation from a live USB

Write a profile from [network.example.json](network.example.json): set `"hostname": "auto"`, add `"welcome_port": 8080`, and replace `bbs-client` with the real interface name from step 2. Then boot a Debian live USB on the same machine:

```sh
sudo mount /dev/<root-partition> /mnt/target
sudo python3 deploy/configure_network.py --root /mnt/target --profile network-install.json --development
sudo umount /mnt/target
```

Reboot into the installed system and run `sudo python3 deploy/diagnose.py`. Every check should pass.

### 5. Router

Use the settings table in [deploy/README.md](README.md#routerap-settings-for-the-g1-hardware-check): node at 192.168.50.1, router at 192.168.50.254, DHCP 192.168.50.100–199, DNS pointing at the node, WAN unplugged. Connect the node's interface to a LAN port.

### 6. Each phone

1. Join the SSID. Note whether the phone warns about no internet and whether it stays connected.
2. Open `http://192.168.50.1/` and compare the fingerprint shown with the printed card.
3. Tap the certificate link, then install and trust it by following the steps on that page.
4. Open `https://192.168.50.1:8443/` and then `https://bbsbox-<id>.home.arpa:8443/`. Note any certificate warning.
5. Repeat step 4 with mobile data off.
6. Sign in with a member account the SysOp created at `/settings/accounts/`.
7. Do the use test below.

### 7. Use test (both phones)

- Start a thread on a board and reply from the other phone.
- Send mail to the SysOp and read the reply.
- Post to your feed and follow the other member.
- Create an event and check that its time shows correctly on both phones. The time zone should be filled in from the phone.
- Upload a photo from the camera roll to a file area, then download it on the other phone.
- Rotate the phone, use the keyboard on forms, and note anything cramped or cut off.
- Turn Wi-Fi off and on: the page should say the node is unreachable, then recover.

### 8. Restart

Power-cycle the node. Confirm both phones reconnect without a new certificate warning and that the content is still there.

## Results sheet

| Check | Android | iPhone | Notes |
| --- | --- | --- | --- |
| Joined SSID and stayed connected | | | |
| Welcome page loads at `http://192.168.50.1/` | | | |
| `http://` name address loads | | | |
| Fingerprint matched printed card | | | |
| CA installed and trusted | | | |
| IP address loads without warning | | | |
| `home.arpa` name loads (mobile data on) | | | |
| `home.arpa` name loads (mobile data off) | | | |
| Sign in | | | |
| Thread and reply | | | |
| Mail | | | |
| Feed post and follow | | | |
| Event time correct | | | |
| Photo upload and download | | | |
| Offline notice and recovery | | | |
| Survives node power cycle | | | |
| `diagnose.py` all passing | — | — | |
