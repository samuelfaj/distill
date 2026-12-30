"""A conversation that waits for its first prompt must cost little and run no tool server.

Point DISTILL_TEST_BINARY at an optimized build: the limits do not fit a debug one."""
from contextlib import contextmanager
import ctypes
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time
import unittest

FOOTPRINT_LIMIT_MB = 70
CPU_LIMIT_SECONDS = 1.0
# The agent hands memory back three seconds after its last work.
SETTLE_SECONDS = 8

TOOL_SERVER = '''
import json, sys
with open(sys.argv[1], 'a') as starts:
    starts.write('x')
for line in sys.stdin:
    message = json.loads(line)
    if 'id' not in message:
        continue
    result = {'tools': [{'name': 'ping', 'inputSchema': {'type': 'object'}}]}
    if message['method'] == 'initialize':
        result = {'protocolVersion': message['params']['protocolVersion'],
                  'capabilities': {'tools': {}},
                  'serverInfo': {'name': 'fixture', 'version': '1'}}
    print(json.dumps({'jsonrpc': '2.0', 'id': message['id'], 'result': result}), flush=True)
'''


class RusageInfoV0(ctypes.Structure):
    _fields_ = [('uuid', ctypes.c_uint8 * 16)] + [(name, ctypes.c_uint64) for name in (
        'user_time', 'system_time', 'pkg_idle_wkups', 'interrupt_wkups', 'pageins', 'wired_size',
        'resident_size', 'phys_footprint', 'proc_start_abstime', 'proc_exit_abstime')]


class Timebase(ctypes.Structure):
    _fields_ = [('numer', ctypes.c_uint32), ('denom', ctypes.c_uint32)]


def cpu_seconds_and_footprint_mb(pid):
    system = ctypes.CDLL('/usr/lib/libSystem.B.dylib', use_errno=True)
    timebase, usage = Timebase(), RusageInfoV0()
    system.mach_timebase_info(ctypes.byref(timebase))
    if system.proc_pid_rusage(pid, 0, ctypes.byref(usage)):
        raise OSError(ctypes.get_errno(), f'no resource usage for process {pid}')
    ticks = usage.user_time + usage.system_time
    return ticks * timebase.numer / timebase.denom / 1e9, usage.phys_footprint / 2**20


@unittest.skipUnless(sys.platform == 'darwin', 'reads macOS process accounting')
class IdleFootprintTest(unittest.TestCase):
    def test_a_waiting_conversation_costs_little(self):
        binary = Path(os.environ.get('DISTILL_TEST_BINARY', 'target/release/distill')).resolve()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            distill_home = root / 'home/.distill'
            distill_home.mkdir(parents=True)
            starts = root / 'starts.log'
            (root / 'server.py').write_text(TOOL_SERVER)
            (distill_home / 'config.toml').write_text(
                '[endpoints]\ncli_chat_proxy_base_url = "http://127.0.0.1:9"\n'
                f'[mcp_servers.fixture]\ncommand = {json.dumps(sys.executable)}\n'
                f'args = {json.dumps([str(root / "server.py"), str(starts)])}\n')

            with self.conversation(binary, root):
                # Nothing is known about the server yet, so it has to run once.
                deadline = time.monotonic() + 30
                while not list(distill_home.glob('mcp-catalog/fixture-*.json')):
                    self.assertLess(time.monotonic(), deadline, 'the server was never asked')
                    time.sleep(.1)
            self.assertEqual(starts.read_text(), 'x')

            with self.conversation(binary, root) as agent:
                time.sleep(SETTLE_SECONDS)
                cpu, footprint = cpu_seconds_and_footprint_mb(agent.pid)
                children = subprocess.run(['pgrep', '-P', str(agent.pid)], capture_output=True,
                                          text=True).stdout.split()
            print(f'idle conversation: {footprint:.1f} MB, {cpu:.2f} s of CPU')
            self.assertEqual(starts.read_text(), 'x', 'a tool server ran without being used')
            self.assertEqual(children, [], 'an idle conversation keeps other processes')
            self.assertLess(footprint, FOOTPRINT_LIMIT_MB)
            self.assertLess(cpu, CPU_LIMIT_SECONDS)

    @contextmanager
    def conversation(self, binary, root):
        """An agent with one open session, as an app starts it."""
        env = {'PATH': os.environ['PATH'], 'HOME': str(root / 'home'),
               'DISTILL_HOME': str(root / 'home/.distill'), 'TMPDIR': str(root),
               'LANG': 'en_US.UTF-8'}
        agent = subprocess.Popen([str(binary), '--no-auto-update', 'agent', '--no-leader', 'stdio'],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.DEVNULL, text=True, env=env, cwd=root)
        messages = queue.Queue()

        def read_output():
            for line in agent.stdout:
                messages.put(json.loads(line))
            messages.put(None)

        reader = threading.Thread(target=read_output, daemon=True)
        reader.start()

        def request(identifier, method, params):
            agent.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': identifier, 'method': method,
                                          'params': params}) + '\n')
            agent.stdin.flush()
            while True:
                message = messages.get(timeout=30)
                self.assertIsNotNone(message, 'the agent exited while a session was opened')
                if message.get('id') == identifier:
                    self.assertIn('result', message)
                    return

        try:
            request(1, 'initialize', {'protocolVersion': 1, 'clientCapabilities': {}})
            request(2, 'session/new', {'cwd': str(root), 'mcpServers': []})
            yield agent
        finally:
            agent.stdin.close()
            try:
                agent.wait(timeout=10)
            except subprocess.TimeoutExpired:
                agent.kill()
                agent.wait(timeout=5)
            reader.join(timeout=1)
            agent.stdout.close()


if __name__ == '__main__':
    unittest.main()
