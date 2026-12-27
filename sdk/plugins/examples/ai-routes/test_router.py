import asyncio
import base64
import hmac
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import router


class Routes(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        (self.root/'key').write_bytes(bytes([1])*32)
        redirect = patch.object(router, 'ROOT', self.root)
        redirect.start()
        self.addCleanup(redirect.stop)

    def test_bad_upstream_and_forged_credentials_fail_closed(self):
        with self.assertRaises(ValueError):
            router.Router(dict(direct=None, via=1234, alternate=1111))
        token = base64.b64encode(b'omp-1:route')
        with self.assertRaises(ValueError):
            router.parse(b'CONNECT example.org:443 HTTP/1.1\r\nProxy-Authorization: Basic '+token+b'\r\n\r\n', bytes([1])*32)

    def test_isolation_and_fallback_order(self):
        router.main(['set', 'omp-42', 'alternate'])
        self.assertEqual(router.mode('omp-42'), 'alternate')
        self.assertEqual(router.mode('agy-42'), 'auto')
        self.assertEqual(router.mode('omp-43'), 'auto')
        with self.assertRaises(SystemExit):
            router.main(['set', '../42', 'system'])
        health = {'alternate': {'ok': True}, 'via': {'ok': True}, 'direct': {'ok': False}}
        self.assertEqual(router.choose('auto', health), ['via'])
        health['direct']['ok'] = True
        self.assertEqual(router.choose('auto', health), ['direct', 'via'])
        self.assertEqual(router.choose('auto', {}), [])
        self.assertEqual(router.choose('direct', {}), ['direct'])
        self.assertEqual(router.choose('invalid', health), [])

    def test_only_secondary_dials_relay(self):
        source = self.root/'client.json'
        original = {'outbounds': [{'tag': 'selected', 'streamSettings': {'network': 'ws'}}]}
        source.write_text(json.dumps(original))
        secondary = router.transport(dict(source=str(source), outbound='selected', via=1234, relay=2345))
        self.assertEqual(json.loads(source.read_text()), original)
        self.assertEqual(secondary['outbounds'][0]['streamSettings']['sockopt']['dialerProxy'], 'relay')
        self.assertEqual(secondary['outbounds'][1]['settings']['servers'][0]['port'], 2345)

    async def test_connect_switch_preserves_live_stream_and_strips_proxy_auth(self):
        async def upstream(reader, writer):
            try:
                request = await reader.readuntil(b'\r\n\r\n')
                self.assertNotIn(b'Authorization', request)
                writer.write(b'HTTP/1.1 200 OK\r\n\r\n')
                while data := await reader.read(1024):
                    writer.write(data)
            finally:
                writer.close()

        async def serve(handler):
            server = await asyncio.start_server(handler, router.LOCAL, 0)
            self.addCleanup(server.close)
            return server.sockets[0].getsockname()[1]

        via = await serve(upstream)
        switch = router.Router({'via': via, 'direct': via, 'alternate': via})
        port = await serve(switch.handle)

        async def request(key, code):
            reader, writer = await asyncio.open_connection(router.LOCAL, port)
            self.addCleanup(writer.close)
            tag = hmac.digest(bytes([1])*32, key.encode(), 'sha256').hex()
            token = base64.b64encode(f'{key}:{tag}'.encode())
            writer.write(b'CONNECT example.org:443 HTTP/1.1\r\nProxy-Authorization: Basic '+token+b'\r\n\r\n')
            self.assertIn(code, await asyncio.wait_for(reader.readuntil(b'\r\n\r\n'), 2))
            return reader, writer

        await request('other-1', b'407')
        await request('omp-1', b'502')
        switch.health = {'via': {'ok': True}}
        reader, writer = await request('omp-1', b'200')
        router.main(['set', 'omp-1', 'direct'])
        await request('omp-1', b'200')
        await request('agy-1', b'200')
        self.assertEqual(switch.active, {('omp-1','via'): 1, ('omp-1','direct'): 1, ('agy-1','via'): 1})
        writer.write(b'old')
        self.assertEqual(await asyncio.wait_for(reader.readexactly(3), 2), b'old')
