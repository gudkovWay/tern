"""Loopback CONNECT switch for Tern. No TLS termination or request body logging."""
import asyncio
import base64
import collections
import contextlib
import hmac
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

ROOT = Path(os.getenv('TERN_CONFIG_DIR') or Path(os.getenv('XDG_CONFIG_HOME') or Path.home()/'.config')/'tern')/'ai-routes'
MODES = ('auto', 'direct', 'via', 'alternate', 'system')
KEY = re.compile(r'(omp|agy)-[0-9]{1,20}')
LOCAL = '127.0.0.1'


def save(path, text):
    tmp = path.with_suffix(f'.{os.getpid()}.tmp')
    tmp.write_text(text)
    tmp.replace(path)


def mode(key):
    try:
        return (ROOT/f'{key}.mode').read_text().strip()
    except FileNotFoundError:
        return 'auto'


def choose(requested, health):
    if requested == 'auto':
        return [name for name in ('direct', 'via') if health.get(name, {}).get('ok')]
    return [requested] if requested in MODES else []


def parse(header, secret):
    lines = header.decode('ascii').split('\r\n')
    method, target, version = lines[0].split()
    if method != 'CONNECT' or version not in ('HTTP/1.0', 'HTTP/1.1'):
        raise ValueError('CONNECT required')
    host, port = target.rsplit(':', 1)
    if not re.fullmatch(r'[A-Za-z0-9.-]{1,253}', host) or port != '443':
        raise ValueError('HTTPS only')
    for line in lines[1:]:
        name, _, value = line.partition(':')
        if name.lower() == 'proxy-authorization':
            scheme, token = value.split()
            key, _, tag = base64.b64decode(token, validate=True).decode('ascii').partition(':')
            expected = hmac.digest(secret, key.encode(), 'sha256').hex()
            if scheme.lower() == 'basic' and KEY.fullmatch(key) and hmac.compare_digest(tag, expected):
                return key, host.lower()
    raise ValueError('missing pane')


def transport(config):
    # An independent process: do not modify or restart the shared direct client.
    source = json.loads(Path(config['source']).expanduser().read_text())
    upstream = next(o for o in source['outbounds'] if o['tag'] == config['outbound'])
    upstream['streamSettings'].setdefault('sockopt', {})['dialerProxy'] = 'relay'
    return {'log': {'loglevel': 'warning'}, 'inbounds': [
        {'listen': LOCAL, 'port': config['via'], 'protocol': 'http'}],
        'outbounds': [upstream, {'tag': 'relay', 'protocol': 'socks', 'settings': {
            'servers': [{'address': LOCAL, 'port': config['relay']}]}}]}


async def pipe(reader, writer):
    while chunk := await reader.read(65536):
        writer.write(chunk)
        await writer.drain()
    if writer.can_write_eof():
        writer.write_eof()


async def connect(port, host):
    reader, writer = await asyncio.open_connection(LOCAL, port)
    try:
        writer.write(f'CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n'.encode())
        await writer.drain()
        header = await reader.readuntil(b'\r\n\r\n')
        if not re.match(rb'HTTP/1\.[01] 200 ', header):
            raise ConnectionError('CONNECT rejected')
        return reader, writer
    except BaseException:
        writer.close()
        raise


async def probe(port):
    start = time.monotonic()
    process = await asyncio.create_subprocess_exec(
        'curl', '-q', '-fsS', '--max-time', '6', '--noproxy', '', '--proxy', f'http://{LOCAL}:{port}',
        'https://speed.cloudflare.com/cdn-cgi/trace', stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL)
    data, _ = await process.communicate()
    fields = dict(line.split('=', 1) for line in data.decode(errors='replace').splitlines() if '=' in line)
    return dict(ok=process.returncode == 0 and bool(fields.get('ip')), ip=fields.get('ip'),
                country=fields.get('loc'), ms=round((time.monotonic()-start)*1000), at=int(time.time()))


class Router:
    def __init__(self, config):
        self.config = config
        self.secret = (ROOT/'key').read_bytes()
        if len(self.secret) != 32:
            raise ValueError('invalid route key')
        for name in ('direct', 'via', 'alternate'):
            port = config[name]
            if type(port) is not int or not 1 <= port <= 65535:
                raise ValueError(f'invalid upstream {name}')
        self.health = {}
        self.events = collections.deque(maxlen=150)
        self.active = collections.Counter()
        self.refresh = asyncio.Event()
        self.published = 0
        self.dirty = True

    def record(self, key, host, route, result):
        self.events.appendleft(dict(key=key, host=host, mode=mode(key), route=route,
                                    result=result, at=int(time.time())))
        self.dirty = True

    async def monitor(self):
        while True:
            self.refresh.clear()
            names = ('direct', 'via', 'alternate')
            results = await asyncio.gather(*(probe(self.config[n]) for n in names))
            self.health = dict(zip(names, results))
            self.dirty = True
            with contextlib.suppress(TimeoutError):
                await asyncio.wait_for(self.refresh.wait(), 60 if results[0]['ok'] else 15)

    async def publish(self):
        while True:
            if (ROOT/'check').exists():
                (ROOT/'check').unlink(missing_ok=True)
                self.refresh.set()
            if self.dirty or time.monotonic() - self.published >= 10:
                self.published = time.monotonic()
                save(ROOT/'status.json', json.dumps(dict(at=int(time.time()), health=self.health, events=list(self.events),
                    active=[dict(key=k, route=r, count=v) for (k,r),v in self.active.items() if v])))
                self.dirty = False
            await asyncio.sleep(1)

    async def handle(self, reader, writer):
        upstream = None
        try:
            header = await asyncio.wait_for(reader.readuntil(b'\r\n\r\n'), 5)
            try:
                key, host = parse(header, self.secret)
            except ValueError:
                writer.write(b'HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm="Tern"\r\nContent-Length: 0\r\n\r\n')
                return
            for route in choose(mode(key), self.health):
                try:
                    attempt = asyncio.open_connection(host, 443) if route == 'system' else connect(self.config[route], host)
                    incoming, upstream = await asyncio.wait_for(attempt, 7)
                    break
                except (OSError, EOFError, asyncio.LimitOverrunError):
                    self.record(key, host, route, 'failed')
                    self.refresh.set()
            else:
                self.record(key, host, 'none', 'blocked')
                writer.write(b'HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n')
                return
            self.active[key, route] += 1
            self.record(key, host, route, 'connected')
            writer.write(b'HTTP/1.1 200 Connection Established\r\n\r\n')
            async with asyncio.TaskGroup() as group:
                group.create_task(pipe(reader, upstream))
                group.create_task(pipe(incoming, writer))
        except* (OSError, EOFError, asyncio.LimitOverrunError):
            pass
        finally:
            if upstream is not None:
                upstream.close()
                self.active[key, route] -= 1
                if not self.active[key, route]:
                    del self.active[key, route]
                self.dirty = True
            writer.close()

    async def run(self):
        server = await asyncio.start_server(self.handle, LOCAL, int((ROOT/'port').read_text()), limit=16384)
        async with server, asyncio.TaskGroup() as group:
            group.create_task(self.monitor())
            group.create_task(self.publish())
            await server.serve_forever()


def main(args):
    os.umask(0o077)
    if args == ['check']:
        (ROOT/'check').touch()
    elif len(args) == 3 and args[0] == 'set' and KEY.fullmatch(args[1]) and args[2] in MODES:
        save(ROOT/f'{args[1]}.mode', args[2])
    elif args in (['transport'], ['validate'], ['serve']):
        config = json.loads((ROOT/'upstreams.json').read_text())
        if args != ['serve']:
            # Keep credentials off the command line, disk, stdout and journal.
            argv = [str(Path(config['xray']).expanduser()), 'run', '-format=json', '-c', 'stdin:']
            if args == ['validate']:
                argv.append('-test')
            child = subprocess.run(argv, input=json.dumps(transport(config)).encode())
            raise SystemExit(child.returncode)
        else:
            asyncio.run(Router(config).run())
    else:
        raise SystemExit('expected serve, transport, validate, check or set AGENT-PANE MODE')


if __name__ == '__main__':
    main(sys.argv[1:])
