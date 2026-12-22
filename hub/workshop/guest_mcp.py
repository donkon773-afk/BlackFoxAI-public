"""MCP гостя: тот же X11-дисплей, что виден человеку через Xpra. Только stdlib."""
import base64
import hmac
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time
import http.client
import ipaddress
import select
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PROGRAMS = {name: ["/usr/bin/" + name] for name in ("gimp", "inkscape", "qgis", "wireshark")}
TITLES = {"list_windows": "Список окон", "launch": "Открыть программу", "screenshot": "Снимок экрана",
          "click": "Нажать мышью", "type": "Ввести текст", "key": "Нажать клавиши",
          "radio_install": "Установить отдельный набор радио", "radio_start": "Открыть веб-приёмник",
          "radio_stop": "Остановить веб-приёмник", "radio_status": "Состояние радио в Мастерской"}
TITLES.update(code_install='Установить редактор', code_start='Запустить редактор', code_stop='Остановить редактор', code_status='Состояние редактора')
CODE_SHA256 = 'e4825ae7afb441dfa63a4f579c121569de7c7958d2f35c3d18d803c8a3c7018f'
CODE_SIZE = 270790270
CODE_UNIT = '''[Unit]
Description=Редактор Мастерской
[Service]
ExecStart=/usr/bin/code-server --bind-addr 127.0.0.1:8080 --auth none --disable-telemetry --disable-update-check /home/workshop
Restart=on-failure
[Install]
WantedBy=default.target
'''

# Привилегии нужны только dpkg; помощник не принимает путей, команд или сумм от клиента.
CODE_ROOT_HELPER = '''#!/usr/bin/python3
import hashlib, os, pathlib, shutil, subprocess, sys
try:
    if sys.argv[1:] != ['install']:
        raise ValueError()
    source=pathlib.Path('/home/workshop/.cache/blackfox/code-server.deb')
    folder=pathlib.Path('/var/lib/blackfox/code');folder.mkdir(parents=True, exist_ok=True)
    os.chmod(folder, 0o700)
    target=folder/'package.deb'
    fd=os.open(source, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(fd, 'rb') as src, target.open('wb') as dst:
        if os.fstat(src.fileno()).st_size != 270790270:
            raise ValueError()
        remaining=270790271
        while remaining:
            block=src.read(min(1024*1024,remaining))
            if not block:break
            dst.write(block);remaining-=len(block)
    os.chmod(target, 0o600)
    h=hashlib.sha256()
    with target.open('rb') as f:
        for block in iter(lambda:f.read(1024*1024), b''):
            h.update(block)
    if target.stat().st_size != 270790270 or h.hexdigest() != 'e4825ae7afb441dfa63a4f579c121569de7c7958d2f35c3d18d803c8a3c7018f':
        raise ValueError()
    subprocess.run(['systemctl','mask','--now','code-server@.service'],check=True,timeout=30)
    subprocess.run(['apt-get','install','--no-download','-y','--no-install-recommends',str(target)],check=True,timeout=600)
    target.unlink()
except Exception:
    print('Не удалось установить редактор: проверьте пакет и зависимости Debian',file=sys.stderr)
    sys.exit(1)
'''

# Отдельный набор, в базовую установку Debian не входит. Список извлекает postinstall.sh.
RADIO_PACKAGES = ('rtl-sdr', 'rtl-433', 'soapysdr-tools', 'soapysdr-module-rtlsdr', 'soapysdr-module-remote', 'openwebrx')

# Куратор сверяет адрес и SHA256 ключа по официальному репозиторию. Пустая сумма
# закрывает установку ДО сети. Сам apt дополнительно проверяет подписи индексов.
RADIO_KEY_URL = 'https://luarvique.github.io/ppa/openwebrx-plus.gpg'
RADIO_KEY_SHA256 = 'bf68f837f4b793d664b467db8eac7462509d1712c8589fa03d4ebc35cdd3c1bf'  # сверено куратором 01.12.2026
RADIO_ROOT_HELPER = r'''#!/usr/bin/python3
import hashlib, ipaddress, json, os, pathlib, re, subprocess, sys, time, urllib.request
def run(argv):
    subprocess.run(argv, check=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=600)
def main():
    if os.geteuid() != 0 or len(sys.argv) != 2 or sys.argv[1] not in ('install', 'start', 'stop'):
        raise ValueError('Недопустимое действие радио')
    action = sys.argv[1]
    if action == 'install':
        from importlib.machinery import SourceFileLoader
        module = SourceFileLoader('radio_guest', '/opt/blackfox/guest_mcp.py').load_module()
        if not re.fullmatch('[0-9a-fA-F]{64}', module.RADIO_KEY_SHA256):
            raise ValueError('Нет проверенной суммы SHA256 ключа репозитория OpenWebRX+')
        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *a, **k):
                raise ValueError('Перенаправление ключа запрещено')
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
        with opener.open(module.RADIO_KEY_URL, timeout=15) as response:
            key = response.read(1024*1024+1)
        if len(key) > 1024*1024 or hashlib.sha256(key).hexdigest().lower() != module.RADIO_KEY_SHA256.lower():
            raise ValueError('Не совпала сумма ключа OpenWebRX+')
        # Пакет не должен успеть открыть слушатель во время postinst.
        run(['systemctl','mask','--now','openwebrx'])
        run(['apt-get','update'])
        run(['apt-get','install','-y','--no-install-recommends','gpg','ca-certificates'])
        keyfile=pathlib.Path('/usr/share/keyrings/blackfox-openwebrx.gpg')
        if key.startswith(b'-----BEGIN PGP PUBLIC KEY BLOCK-----'):
            decoded=subprocess.run(['gpg','--dearmor'],input=key,check=True,capture_output=True,timeout=10).stdout
            keyfile.write_bytes(decoded)
        else:
            keyfile.write_bytes(key)
        pathlib.Path('/etc/apt/sources.list.d/blackfox-openwebrx.list').write_text('deb [signed-by=/usr/share/keyrings/blackfox-openwebrx.gpg] https://luarvique.github.io/ppa/trixie ./\n')
        run(['apt-get','update'])
        run(['apt-get','install','-y','--no-install-recommends',*module.RADIO_PACKAGES])
        marker=pathlib.Path('/var/lib/blackfox/radio/installed');marker.parent.mkdir(parents=True,exist_ok=True);marker.touch()
        return
    if action == 'stop':
        run(['systemctl','stop','openwebrx'])
        run(['nft','flush','chain','inet','workshop','radio_output'])
        return
    body=json.loads(sys.stdin.read(4097))
    ip=ipaddress.ip_address(body['host']);port=body['port']
    if type(port) is not int or port!=1234 or not (str(ip)=='10.0.2.2' or ip in ipaddress.ip_network('100.64.0.0/10')):
        raise ValueError('Разрешены только хост и узел Tailscale')
    if not pathlib.Path('/var/lib/blackfox/radio/installed').is_file():
        raise ValueError('Сначала установите набор радио')
    run(['systemctl','stop','openwebrx'])
    # Современный пакет читает conf.d; старые сборки — config_webrx.py.
    configdir=pathlib.Path('/etc/openwebrx/openwebrx.conf.d');configdir.mkdir(parents=True,exist_ok=True)
    (configdir/'99-blackfox.conf').write_text('[web]\nport=8073\nipv6=false\nbind_address=127.0.0.1\n')
    pathlib.Path('/etc/openwebrx/config_webrx.py').write_text('web_port = 8073\nweb_ipv6 = False\nweb_bind_address = "127.0.0.1"\n')
    devices={'sdrs':{'blackfox':{'name':'Приёмник BlackFox','type':'rtl_tcp','remote':str(ip)+':'+str(port),
      'profiles':{'default':{'name':'FM','center_freq':100000000,'samp_rate':2048000,'start_freq':100000000,'start_mod':'wfm'}}}}}
    pathlib.Path('/etc/openwebrx/sdrs.json').write_text(json.dumps(devices))
    pathlib.Path('/var/lib/openwebrx/sdrs.json').write_text(json.dumps(devices))
    run(['nft','flush','chain','inet','workshop','radio_output'])
    run(['nft','add','rule','inet','workshop','radio_output','ip','daddr',str(ip),'tcp','dport',str(port),'accept'])
    run(['systemctl','unmask','openwebrx'])
    run(['systemctl','disable','openwebrx'])
    run(['systemctl','start','openwebrx'])
    # Ошибка настройки bind закрывает службу, а не оставляет публичный порт.
    listeners=''
    for attempt in range(50):
        listeners=subprocess.run(['ss','-H','-ltn','sport = :8073'],check=True,capture_output=True,timeout=5).stdout.decode()
        if listeners:
            break
        time.sleep(.2)
    if not listeners or any(line.split()[3] != '127.0.0.1:8073' for line in listeners.splitlines()):
        run(['systemctl','stop','openwebrx'])
        raise ValueError('Порт приёмника должен слушать только loopback')
try:
    main()
except Exception:
    print('Не удалось подготовить радио: проверьте SHA256 ключа, пакеты, адрес приёмника и службу OpenWebRX+',file=sys.stderr)
    sys.exit(1)
'''


def tool_schema(name):
    props, required = {}, []
    if name == "launch":
        props = {"program": {"type": "string", "enum": list(PROGRAMS), "description": "Разрешённая программа"}}
        required = ["program"]
    elif name == "click":
        props = {k: {"type": "integer", "minimum": 0, "maximum": 8191} for k in ("x", "y")}
        props["button"] = {"type": "integer", "enum": [1, 2, 3], "description": "1 — левая, 2 — средняя, 3 — правая"}
        required = ["x", "y"]
    elif name == "type":
        props = {"text": {"type": "string", "maxLength": 4096, "description": "Текст для активного окна"}}
        required = ["text"]
    elif name == "key":
        props = {"key": {"type": "string", "maxLength": 80, "description": "Например Return, ctrl+s, alt+Tab"}}
        required = ["key"]
    elif name == "radio_start":
        props = {"endpoint": {"type": "string", "maxLength": 100, "description": "tcp://127.0.0.1:1234 или адрес Tailscale"}}
        required = ["endpoint"]
    return dict(type="object", properties=props, required=required, additionalProperties=False)


def validate(name, args):
    if not isinstance(name, str) or name not in TITLES or not isinstance(args, dict):
        raise ValueError("Неизвестное действие или неверные параметры")
    spec = tool_schema(name)
    if set(args) - spec["properties"].keys() or any(k not in args for k in spec["required"]):
        raise ValueError("Параметры не совпадают со схемой действия")
    for key, value in args.items():
        prop = spec["properties"][key]
        if prop["type"] == "integer":
            if type(value) is not int or not prop.get("minimum", 0) <= value <= prop.get("maximum", 8191):
                raise ValueError("Координаты и кнопка должны быть целыми числами в пределах экрана")
        elif not isinstance(value, str) or "\0" in value or len(value) > prop.get("maxLength", 80):
            raise ValueError("Недопустимый текст")
        if "enum" in prop and value not in prop["enum"]:
            raise ValueError("Значение отсутствует в разрешённом списке")
    if name == "key" and not re.fullmatch(r"(?:ctrl\+|alt\+|shift\+|super\+){0,4}(?:[a-zA-Z0-9]|F(?:[1-9]|1[0-2])|Return|Tab|Escape|BackSpace|Delete|space|Left|Right|Up|Down|Home|End|Page_Up|Page_Down)", args["key"]):
        raise ValueError("Неподдерживаемое сочетание клавиш")


class Desktop:
    def __init__(self):
        self.lock = threading.RLock()
        self.children = []
        self.radio_busy = False
        self.radio_error = ''
        self.code_busy = False
        self.code_error = ''

    def code(self, name):
        if name == 'code_status':
            p = subprocess.run(['systemctl', '--user', 'is-active', '--quiet', 'workshop-code'], capture_output=True, timeout=5)
            return dict(installed=Path('/usr/bin/code-server').is_file(), running=p.returncode == 0,
                        installing=self.code_busy, error=self.code_error)
        if name == 'code_install':
            if self.code_busy:
                raise ValueError('Редактор уже устанавливается')
            package = Path.home()/'.cache/blackfox/code-server.deb'
            if not package.is_file() or package.stat().st_size != CODE_SIZE:
                raise ValueError('Сначала передайте проверенный пакет с хоста')
            self.code_busy = True
            self.code_error = ''
            def install():
                try:
                    p = subprocess.run(['sudo', '-n', '/usr/local/sbin/blackfox-code', 'install'],
                        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=650)
                    if p.returncode:
                        raise ValueError()
                    folder=Path.home()/'.config/systemd/user';folder.mkdir(parents=True,exist_ok=True)
                    (folder/'workshop-code.service').write_text(CODE_UNIT, encoding='utf-8')
                    self.run(['systemctl', '--user', 'daemon-reload'])
                except (OSError, ValueError, subprocess.SubprocessError):
                    self.code_error = 'Редактор не установлен. Проверьте сумму пакета и зависимости Debian'
                finally:
                    self.code_busy = False
            threading.Thread(target=install, daemon=True).start()
            return {'installing': True}
        if name == 'code_start':
            if not Path('/usr/bin/code-server').is_file() or self.code_busy:
                raise ValueError('Сначала установите редактор и дождитесь завершения')
            # Перезаписываем фиксированный unit: пользователь ВМ не может поменять bind хаба.
            target=Path.home()/'.config/systemd/user/workshop-code.service'
            target.write_text(CODE_UNIT, encoding='utf-8')
            self.run(['systemctl', '--user', 'daemon-reload'])
            self.run(['systemctl', '--user', 'restart', 'workshop-code'])
            listeners = ''
            for _ in range(50):
                listeners=self.run(['ss','-H','-ltn','sport = :8080'])
                if listeners:
                    break
                time.sleep(.2)
            if not listeners or any(line.split()[3] != '127.0.0.1:8080' for line in listeners.splitlines()):
                self.run(['systemctl','--user','stop','workshop-code'])
                raise ValueError('Редактор должен слушать только 127.0.0.1 гостя')
        else:
            self.run(['systemctl', '--user', 'stop', 'workshop-code'])
        return self.code('code_status')

    def radio(self, name, args):
        if name == 'radio_status':
            probe = subprocess.run(['systemctl', 'is-active', '--quiet', 'openwebrx'], timeout=3, capture_output=True)
            return dict(installed=Path('/var/lib/blackfox/radio/installed').is_file(), running=probe.returncode == 0,
                        installing=self.radio_busy, error=self.radio_error)
        if name == 'radio_install':
            if not re.fullmatch(r'[0-9a-fA-F]{64}', RADIO_KEY_SHA256):
                raise ValueError('Нет проверенной суммы SHA256 ключа OpenWebRX+; установка запрещена')
            if self.radio_busy:
                raise ValueError('Дождитесь установки радио')
            self.radio_busy, self.radio_error = True, ''
            def install():
                try:
                    result = subprocess.run(['sudo', '-n', '/usr/local/sbin/blackfox-radio', 'install'],
                        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=1800)
                    if result.returncode:
                        self.radio_error = 'Установка радио не завершена; проверьте ключ и подписанный репозиторий'
                except (OSError, subprocess.SubprocessError):
                    self.radio_error = 'Установка радио не завершена'
                finally:
                    self.radio_busy = False
            threading.Thread(target=install, daemon=True).start()
            return {'installing': True}
        body = None
        if name == 'radio_start':
            from urllib.parse import urlsplit
            u = urlsplit(args['endpoint'])
            ip = ipaddress.ip_address(u.hostname)
            if (u.scheme != 'tcp' or u.port != 1234 or u.username or u.password or u.path or u.query or u.fragment
                    or not (str(ip) == '127.0.0.1' or ip in ipaddress.ip_network('100.64.0.0/10'))):
                raise ValueError('Разрешён только rtl_tcp в loopback или Tailscale')
            body = json.dumps({'host': '10.0.2.2' if str(ip) == '127.0.0.1' else str(ip), 'port': u.port}).encode()
        result = subprocess.run(['sudo', '-n', '/usr/local/sbin/blackfox-radio', 'start' if body else 'stop'],
            input=body, capture_output=True, timeout=30)
        if result.returncode:
            raise ValueError('Радио не запущено: проверьте установку, адрес и службу OpenWebRX+')
        return {'running': bool(body)}

    @staticmethod
    def run(argv, empty_ok=False):
        result = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, timeout=10, shell=False)
        if (result.returncode and not (empty_ok and result.returncode == 1 and not result.stdout)) or len(result.stdout) > 1024 * 1024:
            raise ValueError("Не удалось выполнить действие в окне")
        return result.stdout.decode("utf-8", "replace").strip()

    def call(self, name, args):
        validate(name, args)
        with self.lock:
            if name.startswith('code_'):
                return self.code(name)
            if name.startswith('radio_'):
                return self.radio(name, args)
            if name == "launch":
                self.children = [p for p in self.children if p.poll() is None]
                if len(self.children) >= 24:
                    raise ValueError("Слишком много открытых программ")
                self.children.append(subprocess.Popen(PROGRAMS[args["program"]], shell=False,
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
                return {"note": "Программа открывается"}
            if name == "list_windows":
                ids = self.run(["xdotool", "search", "--onlyvisible", "--name", "."], empty_ok=True).splitlines()
                rows = []
                for ident in ids[:100]:
                    if ident.isdigit():
                        rows.append({"id": ident, "title": self.run(["xdotool", "getwindowname", ident])[:500]})
                return {"windows": rows}
            if name == "screenshot":
                with tempfile.TemporaryDirectory() as folder:
                    path = Path(folder) / "frame.png"
                    self.run(["import", "-window", "root", str(path)])
                    # Xpra перенаправляет рисование окон в отдельные буферы.
                    # Поэтому один снимок root может не содержать их содержимое.
                    # Накладываем буферы видимых окон с координатами того же X11.
                    stacking = self.run(["xprop", "-root", "_NET_CLIENT_LIST_STACKING"])
                    visible = self.run(["xdotool", "search", "--onlyvisible", "--name", "."], empty_ok=True).splitlines()
                    ids = [str(int(v, 16)) for v in re.findall(r"0x[0-9a-fA-F]+", stacking) if str(int(v, 16)) in visible]
                    if not ids:
                        ids = visible
                    for index, ident in enumerate(ids[:32]):
                        if not ident.isdigit():
                            continue
                        try:
                            raw = self.run(["xdotool", "getwindowgeometry", "--shell", ident])
                            geometry = dict(line.split("=", 1) for line in raw.splitlines() if "=" in line)
                            x, y = int(geometry["X"]), int(geometry["Y"])
                            width, height = int(geometry["WIDTH"]), int(geometry["HEIGHT"])
                            if not (-8192 <= x <= 8192 and -8192 <= y <= 8192 and 1 <= width <= 8192 and 1 <= height <= 8192):
                                continue
                            overlay = Path(folder) / ("window-%d.png" % index)
                            self.run(["import", "-window", ident, str(overlay)])
                            self.run(["convert", str(path), str(overlay), "-geometry", "%+d%+d" % (x, y), "-composite", str(path)])
                        except (ValueError, KeyError):
                            # Окно могло закрыться между перечислением и снимком.
                            continue
                    if path.stat().st_size > 16 * 1024 * 1024:
                        raise ValueError("Снимок больше 16 МБ")
                    data = path.read_bytes()
                if not data.startswith(b"\x89PNG\r\n\x1a\n"):
                    raise ValueError("Снимок не является PNG")
                return {"png_b64": base64.b64encode(data).decode("ascii")}
            if name == "click":
                size = self.run(["xdotool", "getdisplaygeometry"]).split()
                if len(size) != 2 or args["x"] >= int(size[0]) or args["y"] >= int(size[1]):
                    raise ValueError("Точка находится за пределами экрана")
                self.run(["xdotool", "mousemove", "--sync", str(args["x"]), str(args["y"]), "click", str(args.get("button", 1))])
            elif name == "type":
                self.run(["xdotool", "type", "--clearmodifiers", "--delay", "1", "--", args["text"]])
            elif name == "key":
                self.run(["xdotool", "key", "--clearmodifiers", args["key"]])
            return {"note": "Действие выполнено"}


def server(token, port=14501, desktop=None):
    if len(token) < 32:
        raise ValueError("Ключ гостевого сервера слишком короткий")
    desktop = desktop or Desktop()
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass  # Текст ввода, ключ и снимки не журналируются.

        def reply(self, status, data):
            raw = json.dumps(data, ensure_ascii=False).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(raw)

        def do_POST(self):
            if self.path.startswith('/x/code/'):
                return self.code_proxy()
            if self.path.startswith('/x/openwebrx/'):
                return self.radio_proxy()
            self.connection.settimeout(15)
            if not hmac.compare_digest(self.headers.get("Authorization", "").encode("utf-8"), ("Bearer " + token).encode("utf-8")):
                return self.reply(403, {"error": "Нет доступа к гостю"})
            if self.path != "/mcp" or self.headers.get("Origin") or self.headers.get("Transfer-Encoding"):
                return self.reply(400, {"error": "Запрос отклонён"})
            try:
                if len(self.headers.get_all("Content-Length", [])) != 1:
                    raise ValueError("Неверная длина запроса")
                length = int(self.headers.get("Content-Length", "0"))
                if not 1 <= length <= 32768:
                    raise ValueError("Запрос слишком большой")
                msg = json.loads(self.rfile.read(length))
                rid, method = msg.get("id"), msg.get("method")
                if method == "initialize":
                    result = {"protocolVersion": "2024-11-05", "serverInfo": {"name": "workshop", "version": "1"}, "capabilities": {"tools": {}}}
                elif method == "ping":
                    result = {"ready": Path.home().joinpath(".config/blackfox/installed").is_file()
                              and bool(desktop.run(["xdotool", "getdisplaygeometry"]))}
                elif method == "tools/list":
                    result = {"tools": [{"name": n, "description": t, "inputSchema": tool_schema(n)} for n, t in TITLES.items()]}
                elif method == "tools/call":
                    p = msg.get("params", {})
                    data = desktop.call(p.get("name"), p.get("arguments", {}))
                    image = data.pop("png_b64", None)
                    result = {"content": [{"type": "text", "text": json.dumps(data, ensure_ascii=False)}]}
                    if image:
                        result["content"].append({"type": "image", "mimeType": "image/png", "data": image})
                else:
                    raise ValueError("Неизвестный метод")
                self.reply(200, {"jsonrpc": "2.0", "id": rid, "result": result})
            except (ValueError, TypeError, AttributeError, OSError, subprocess.SubprocessError):
                self.reply(400, {"error": "Не удалось выполнить запрос гостя; проверьте параметры и дисплей"})

        def do_PUT(self):
            if self.path.startswith('/x/code/'):
                return self.code_proxy()
            if (self.path != '/code-package' or self.headers.get('Origin') or self.headers.get('Transfer-Encoding')
                    or not hmac.compare_digest(self.headers.get('Authorization', '').encode(), ('Bearer ' + token).encode())):
                return self.reply(403, {'error': 'Нет доступа к пакету редактора'})
            try:
                if len(self.headers.get_all('Content-Length', [])) != 1 or self.headers.get('Content-Length') != str(CODE_SIZE):
                    raise ValueError()
                folder = Path.home()/'.cache/blackfox'
                folder.mkdir(parents=True, exist_ok=True)
                if folder.is_symlink():
                    raise ValueError()
                with desktop.lock:
                    if desktop.code_busy:
                        raise ValueError()
                    # Случайное имя не даёт клиенту подменить целевой файл симлинком.
                    with tempfile.NamedTemporaryFile(dir=folder, delete=False) as f:
                        temp = Path(f.name)
                        remaining, digest = CODE_SIZE, hashlib.sha256()
                        self.connection.settimeout(30)
                        while remaining:
                            block=self.rfile.read(min(65536,remaining))
                            if not block:
                                raise ValueError()
                            f.write(block);digest.update(block);remaining-=len(block)
                    if digest.hexdigest() != CODE_SHA256:
                        raise ValueError()
                    temp.replace(folder/'code-server.deb')
                return self.reply(200, {'ok': True})
            except (OSError, ValueError):
                return self.reply(400, {'error': 'Не совпал размер или SHA256 пакета редактора'})
            finally:
                if 'temp' in locals():
                    temp.unlink(missing_ok=True)

        def code_proxy(self):
            if not hmac.compare_digest(self.headers.get('Authorization', '').encode(), ('token ' + token).encode()):
                return self.reply(403, {'error': 'Нет доступа к редактору'})
            from urllib.parse import unquote, urlsplit
            path = self.path[len('/x/code'):]
            decoded = path.split('?')[0]
            for _ in range(6):
                if '\\' in decoded or any(p in ('.', '..') for p in decoded.split('/')) or '//' in decoded:
                    return self.reply(400, {'error': 'Неверный путь редактора'})
                value = unquote(decoded)
                if value == decoded:
                    break
                decoded = value
            if '%' in decoded:
                return self.reply(400, {'error': 'Неверный путь редактора'})
            conn = http.client.HTTPConnection('127.0.0.1', 8080, timeout=20)
            sent = False
            try:
                length = int(self.headers.get('Content-Length', '0'))
                if not 0 <= length <= 40*1024*1024 or self.headers.get('Transfer-Encoding') or len(self.headers.get_all('Content-Length', [])) > 1:
                    raise ValueError()
                headers = {k:v for k,v in self.headers.items() if k.lower() in ('content-type','accept','accept-encoding','range','if-none-match',
                    'upgrade','connection','sec-websocket-key','sec-websocket-version','sec-websocket-protocol','sec-websocket-extensions')}
                headers.update(Host='127.0.0.1:8080', Origin='http://127.0.0.1:8080')
                headers['X-Forwarded-Prefix']='/x/code'
                conn.request(self.command, path, body=self.rfile.read(length) if length else None, headers=headers)
                sock = conn.sock
                response = conn.getresponse()
                self.send_response(response.status)
                for key, value in response.getheaders():
                    if key.lower() in ('content-type','content-encoding','content-length','etag','last-modified','accept-ranges','content-range',
                            'upgrade','sec-websocket-accept','sec-websocket-protocol','sec-websocket-extensions'):
                        self.send_header(key, value)
                    if key.lower() == 'location':
                        u=urlsplit(value)
                        if u.netloc or u.scheme or any(p in ('.','..') for p in unquote(u.path).split('/')):
                            raise ValueError()
                        self.send_header(key, '/x/code/' + value.lstrip('/'))
                self.send_header('Connection','Upgrade' if response.status == 101 else 'close')
                self.end_headers();self.wfile.flush();sent=True
                if response.status == 101:
                    stopped=threading.Event();sock.settimeout(None);self.connection.settimeout(None)
                    def copy(reader,target):
                        try:
                            while not stopped.is_set():
                                block=reader.read1(65536)
                                if not block:
                                    break
                                target.sendall(block)
                        except (OSError, ValueError):
                            pass
                        finally:
                            stopped.set()
                    threads=[threading.Thread(target=copy,args=(self.rfile,sock),daemon=True),
                             threading.Thread(target=copy,args=(response.fp,self.connection),daemon=True)]
                    for t in threads:t.start()
                    stopped.wait()
                    for s in (sock,self.connection):
                        try:s.shutdown(2)
                        except OSError:pass
                    for t in threads:t.join(timeout=2)
                elif self.command != 'HEAD':
                    while True:
                        block=response.read1(65536)
                        if not block:break
                        self.wfile.write(block);self.wfile.flush()
            except (OSError, ValueError, http.client.HTTPException):
                if not sent:self.reply(502, {'error': 'Редактор не ответил'})
            finally:
                conn.close()
                self.close_connection=True

        def radio_proxy(self):
            if not hmac.compare_digest(self.headers.get('Authorization', '').encode(), ('token ' + token).encode()):
                return self.reply(403, {'error': 'Нет доступа к радио'})
            path = self.path[len('/x/openwebrx'):]
            from urllib.parse import unquote
            if any(p in ('.', '..') for p in unquote(path.split('?')[0]).split('/')) or '\\' in path:
                return self.reply(400, {'error': 'Неверный путь радио'})
            conn = http.client.HTTPConnection('127.0.0.1', 8073, timeout=15)
            try:
                length = int(self.headers.get('Content-Length', '0'))
                if not 0 <= length <= 1048576 or self.headers.get('Transfer-Encoding'):
                    raise ValueError()
                headers = {k: v for k, v in self.headers.items() if k.lower() in (
                    'content-type', 'accept', 'upgrade', 'connection', 'sec-websocket-key', 'sec-websocket-version', 'sec-websocket-protocol')}
                headers['Host'] = '127.0.0.1:8073'
                headers['Origin'] = 'http://127.0.0.1:8073'
                conn.request(self.command, path, body=self.rfile.read(length) if length else None, headers=headers)
                sock = conn.sock
                response = conn.getresponse()
                if response.status == 101:
                    self.send_response(101)
                    for key in ('Upgrade', 'Connection', 'Sec-WebSocket-Accept', 'Sec-WebSocket-Protocol'):
                        if response.getheader(key):
                            self.send_header(key, response.getheader(key))
                    self.end_headers();self.wfile.flush()
                    sock.settimeout(None);self.connection.settimeout(None)
                    while True:
                        readers, _, _ = select.select([sock, self.connection], [], [], 30)
                        if not readers:
                            continue
                        for reader in readers:
                            chunk = reader.recv(65536)
                            if not chunk:
                                return
                            (self.connection if reader is sock else sock).sendall(chunk)
                else:
                    raw = response.read(8*1024*1024+1)
                    if len(raw)>8*1024*1024:
                        raise ValueError()
                    content_type = response.getheader('Content-Type', '')
                    if any(t in content_type for t in ('text/html', 'javascript', 'text/css')):
                        # У OpenWebRX встречаются ссылки от корня. Префикс остаётся в шлюзе.
                        raw = re.sub(rb'(["\x27])/(?!/|x/openwebrx/)', rb'\1/x/openwebrx/', raw)
                    self.send_response(response.status)
                    self.send_header('Content-Type', content_type)
                    self.send_header('Content-Length', str(len(raw)))
                    self.send_header('Cache-Control', 'no-store')
                    self.end_headers()
                    if self.command != 'HEAD':
                        self.wfile.write(raw)
            except (OSError, ValueError, http.client.HTTPException):
                self.reply(502, {'error': 'Веб-приёмник не ответил'})
            finally:
                conn.close()

        def do_GET(self):
            if self.path.startswith('/x/code/'):
                return self.code_proxy()
            if self.path.startswith('/x/openwebrx/'):
                return self.radio_proxy()
            return self.reply(404, {'error': 'Страница не найдена'})

        do_HEAD = do_GET
        do_PATCH = do_POST
        do_DELETE = do_POST
        do_OPTIONS = do_GET
    return ThreadingHTTPServer(("127.0.0.1", port), Handler)


if __name__ == "__main__":
    server(Path.home().joinpath(".config/blackfox/mcp.token").read_text().strip()).serve_forever()
