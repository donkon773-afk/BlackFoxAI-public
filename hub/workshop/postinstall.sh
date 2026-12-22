#!/bin/bash
# Выполняется root внутри Debian, не на хосте. Секреты не выводить (без set -x).
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
user=workshop
home=/home/$user
gpasswd -d "$user" sudo 2>/dev/null || true
passwd -l root
install -d -m 700 "$home/.config/blackfox"
printf '%s' '__MCP_TOKEN__' > "$home/.config/blackfox/mcp.token"
chmod 600 "$home/.config/blackfox/mcp.token"
apt-get update
# Имена проверяются по подписанным индексам текущего Debian 13, а не угадываются.
if ! apt-cache show xpra >/dev/null 2>&1 || ! apt-cache show xpra-html5 >/dev/null 2>&1; then
    # extrepo проверяет подпись каталога Debian и контрольную сумму ключа Xpra.
    # Никаких curl | sh, apt-key или trusted=yes.
    apt-get install -y extrepo ca-certificates
    extrepo enable xpra
    apt-get update
fi
apt-cache show xpra >/dev/null
apt-cache show xpra-html5 >/dev/null
echo 'wireshark-common wireshark-common/install-setuid boolean false' | debconf-set-selections
apt-get install -y --no-install-recommends xpra xpra-html5 openbox xdotool python3 \
    gimp inkscape qgis wireshark imagemagick x11-utils xauth xvfb dbus-x11 \
    socat nftables locales build-essential dkms linux-headers-amd64 podman libcap2-bin
sed -i 's/^# *ru_RU.UTF-8 UTF-8/ru_RU.UTF-8 UTF-8/' /etc/locale.gen
locale-gen
# Запрещаем захват пакетов с привилегиями root: просмотр pcap остаётся доступным.
chmod u-s,g-s /usr/bin/dumpcap
setcap -r /usr/bin/dumpcap 2>/dev/null || true
test -z "$(getcap /usr/bin/dumpcap)"
# Дополнения с поставляемого VirtualBox ISO. Отсутствие или ошибка — отказ установки.
install -d /mnt/blackfox-additions
ga_device=
for dev in /dev/sr*; do
    if mount -o ro "$dev" /mnt/blackfox-additions 2>/dev/null; then
        if test -f /mnt/blackfox-additions/VBoxLinuxAdditions.run; then ga_device=$dev; break; fi
        umount /mnt/blackfox-additions
    fi
done
test -n "$ga_device"
set +e
sh /mnt/blackfox-additions/VBoxLinuxAdditions.run --nox11
ga_status=$?
set -e
# Код 2 означает: установленным модулям нужна перезагрузка.
test "$ga_status" = 0 || test "$ga_status" = 2
umount /mnt/blackfox-additions
install -d -m 755 /opt/blackfox
base64 -d > /opt/blackfox/guest_mcp.py <<'BLACKFOX_GUEST_PY'
__GUEST_MCP_B64__
BLACKFOX_GUEST_PY
chmod 644 /opt/blackfox/guest_mcp.py
# Радио устанавливается отдельно, только по кнопке супер-админа хаба.
# Небольшой root-помощник с тремя фиксированными действиями; произвольных команд нет.
python3 - <<'RADIO_HELPER'
import importlib.util
from pathlib import Path
spec = importlib.util.spec_from_file_location('guest', '/opt/blackfox/guest_mcp.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
Path('/usr/local/sbin/blackfox-radio').write_text(module.RADIO_ROOT_HELPER)
Path('/etc/blackfox-radio-packages').write_text('\n'.join(module.RADIO_PACKAGES) + '\n')
Path('/usr/local/sbin/blackfox-code').write_text(module.CODE_ROOT_HELPER)
RADIO_HELPER
chmod 755 /usr/local/sbin/blackfox-radio
chmod 755 /usr/local/sbin/blackfox-code
apt-get install -y --no-install-recommends sudo
cat > /etc/sudoers.d/blackfox-radio <<'RADIO_SUDO'
workshop ALL=(root) NOPASSWD: /usr/local/sbin/blackfox-radio install, /usr/local/sbin/blackfox-radio start, /usr/local/sbin/blackfox-radio stop
RADIO_SUDO
chmod 440 /etc/sudoers.d/blackfox-radio
visudo -cf /etc/sudoers.d/blackfox-radio
printf '%s\n' 'workshop ALL=(root) NOPASSWD: /usr/local/sbin/blackfox-code install' > /etc/sudoers.d/blackfox-code
chmod 440 /etc/sudoers.d/blackfox-code
visudo -cf /etc/sudoers.d/blackfox-code
install -d "$home/.config/systemd/user"
cat > "$home/.config/systemd/user/workshop-xpra.service" <<'UNIT'
[Unit]
Description=Окна мастерской
[Service]
Environment=LANG=ru_RU.UTF-8
Environment=XAUTHORITY=/home/workshop/.Xauthority
# В режиме отдельных окон Xpra сам является оконным менеджером.
# Openbox установлен для работы с полным рабочим столом, второй WM здесь не запускаем.
ExecStart=/usr/bin/xpra start :100 --daemon=no --bind-tcp=127.0.0.1:14500 --html=on --exit-with-children=no --mdns=no --webcam=no --pulseaudio=no --printing=no --file-transfer=no --open-files=no
Restart=on-failure
[Install]
WantedBy=default.target
UNIT
cat > "$home/.config/systemd/user/workshop-mcp.service" <<'UNIT'
[Unit]
Description=Управление окнами мастерской
After=workshop-xpra.service
# Wants, а не Requires: перезапуск Xpra не должен навсегда гасить сервер MCP.
Wants=workshop-xpra.service
StartLimitIntervalSec=0
[Service]
Environment=DISPLAY=:100
Environment=LANG=ru_RU.UTF-8
Environment=XAUTHORITY=/home/workshop/.Xauthority
ExecStart=/usr/bin/python3 /opt/blackfox/guest_mcp.py
Restart=always
RestartSec=3
[Install]
WantedBy=default.target
UNIT
# NAT не перенаправляет в loopback гостя: мосты без shell и без root.
for port in 14500 14501; do
cat > "$home/.config/systemd/user/workshop-bridge-$port.service" <<UNIT
[Unit]
Description=Внутренний мост мастерской $port
# network-online.target в пользовательском менеджере не действует: ждём адрес повторами.
StartLimitIntervalSec=0
[Service]
ExecStart=/usr/bin/socat TCP4-LISTEN:$((port+100)),bind=10.0.2.15,reuseaddr,fork,range=10.0.2.2/32 TCP4:127.0.0.1:$port
Restart=always
RestartSec=3
[Install]
WantedBy=default.target
UNIT
done
# Вход только через NAT от хоста. Исходящий доступ к хосту и частным сетям закрыт.
cat > /etc/nftables.conf <<'NFT'
#!/usr/sbin/nft -f
flush ruleset
table inet workshop {
 chain radio_output { }
 chain input { type filter hook input priority 0; policy drop;
   iifname "lo" accept
   ct state established,related accept
   ip saddr 10.0.2.2 tcp dport { 14600, 14601 } accept
   udp sport 67 udp dport 68 accept
 }
 chain output { type filter hook output priority 0; policy accept;
   oifname "lo" accept
   ct state established,related accept
   ip daddr 10.0.2.3 udp dport 53 accept
   ip daddr 10.0.2.3 tcp dport 53 accept
   udp sport 68 udp dport 67 accept
   jump radio_output
   ip daddr { 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10, 169.254.0.0/16, 127.0.0.0/8 } reject
   meta nfproto ipv6 reject
 }
}
NFT
systemctl enable --now nftables
chown -R "$user:$user" "$home/.config"
loginctl enable-linger "$user"
uid=$(id -u "$user")
systemctl start "user@$uid.service"
runuser -u "$user" -- env XDG_RUNTIME_DIR="/run/user/$uid" systemctl --user daemon-reload
runuser -u "$user" -- env XDG_RUNTIME_DIR="/run/user/$uid" systemctl --user enable --now \
    workshop-xpra workshop-mcp workshop-bridge-14500 workshop-bridge-14501
# Только после успешного post-install разрешаем считать машину готовой.
touch "$home/.config/blackfox/installed"
chown "$user:$user" "$home/.config/blackfox/installed"
# После первого старта ядро и Guest Additions должны совпасть.
systemctl --no-block reboot
