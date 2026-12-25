"""Local-only macOS release exercise: type slow, ask, cut, long or ok, then close."""
import argparse
import json
import os
import subprocess as sp
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--auto', action='store_true', help='requires --features window-smoke')
parser.add_argument('--idle', action='store_true', help='sample an idle release for 3s, then terminate only the spawned process')
args = parser.parse_args()
auto, idle = args.auto, args.idle
if auto and idle:
    parser.error('choose --auto or --idle')
requests = []


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        if self.path != '/v1/chat/completions':
            return self.send_error(404)
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        assert body['stream'] and len(body['tools']) == 4
        if auto:
            assert body['model'] == 'fixture/window'
            assert self.headers.get('Authorization') == 'Bearer window-fixture'
        last = body['messages'][-1]
        cmd = last['content'].strip().lower()
        scenario = cmd if cmd in ('slow', 'ask', 'cut', 'long') else 'ok'
        requests.append('tool' if last['role'] == 'tool' else scenario)
        print('request:', scenario, last['role'], flush=True)
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()

        def send(delta, finish=None):
            data = {'choices': [{'index': 0, 'delta': delta, 'finish_reason': finish}]}
            self.wfile.write(('data: ' + json.dumps(data) + '\n\n').encode())

        try:
            if last['role'] == 'tool':
                assert last['tool_call_id'] == 'call_a'
                if auto:
                    assert json.loads(last['content'])['error'] == 'ToolDenied'
                    send({'content': 'Ответ: 42'})
                else:
                    send({'content': 'Denied, continuing.' if 'tooldenied' in cmd else 'Approved, continuing.'})
            elif scenario == 'slow':
                send({'content': 'Начало · '})
                for _ in range(90):
                    time.sleep(1)
                    send({'content': ' . '})
            elif scenario == 'ask':
                send({'tool_calls': [{'index': 0, 'id': 'call_a', 'type': 'function',
                    'function': {'name':'shell', 'arguments':json.dumps({'argv':['echo','fixture']})}}]})
            elif scenario == 'long':
                for _ in range(2000):
                    send({'content':' data' * 100})
                    time.sleep(.002)
            elif scenario == 'cut':
                send({'content':'Interrupted'})
                return
            else:
                send({'content':'Ответ: 42'})
            send({}, 'tool_calls' if scenario == 'ask' else 'stop')
            self.wfile.write(b'data: [DONE]\n\n')
        except (BrokenPipeError, ConnectionResetError):
            print('stream disconnected', flush=True)


def sample(pid):
    value = sp.run(['ps', '-o', 'rss=', '-p', str(pid)], capture_output=True).stdout.strip()
    if value.isdigit():
        samples.append(int(value))
    children = sp.run(['pgrep', '-P', str(pid)], capture_output=True).stdout.split()
    return len(children)


def measure(proc):
    while proc.poll() is None:
        children.append(sample(proc.pid))
        time.sleep(.1)


target_dir = Path(os.environ.get('CARGO_TARGET_DIR', 'target')).expanduser().resolve()
target_dir.mkdir(parents=True, exist_ok=True)
binary = (target_dir / 'release' / 'hc-gpui').resolve()
if not binary.is_file():
    raise SystemExit(f'release binary not found: {binary}; run cargo build --locked --release -p hc-gpui first')

with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as httpd, tempfile.TemporaryDirectory(dir=target_dir) as root:
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    env = {k:v for k,v in os.environ.items() if not k.startswith(('HC_', 'HETERION_ROUTER_'))}
    env.update(HC_ROOT=str(Path(root).resolve()), HC_BASE_URL=f'http://127.0.0.1:{httpd.server_port}/v1',
               HC_METRICS='1', HC_MODEL='fixture')
    if auto:
        env.update(HC_PROVIDER='heterion-router', HC_WINDOW_SMOKE='1', HC_MODEL='fixture/window',
                   HETERION_ROUTER_PORT=str(httpd.server_port), HETERION_ROUTER_API_KEY='window-fixture',
                   HC_BASE_URL='http://127.0.0.1:1/v1', HC_API_KEY='wrong-profile')
    frames, samples, children = [], [], []
    first = None
    start = time.monotonic()
    with sp.Popen([binary], env=env, cwd=root, stderr=sp.PIPE, text=True) as proc:
        print('pid', proc.pid, 'bytes', binary.stat().st_size, flush=True)
        monitor = threading.Thread(target=measure, args=(proc,))
        monitor.start()
        timer = threading.Timer(3 if idle else 35, proc.terminate)
        if auto or idle:
            timer.start()
        try:
            for line in proc.stderr:
                elapsed = time.monotonic()-start
                if line.startswith('hc_metrics first_frame_ms='):
                    first = elapsed
                if line.startswith('fixture frame='):
                    frames.append(int(line.split('=')[1].split()[0]))
                if line.startswith(('hc_metrics', 'fixture frame=')):
                    print(round(elapsed, 3), line.strip(), 'KiB', samples[-1:], flush=True)
            print('exit', proc.wait(), flush=True)
        finally:
            timer.cancel()
            monitor.join()
        print('sampled peak KiB', max(samples, default=0), 'last', samples[-3:],
              'max children', max(children, default=0), 'samples', len(samples))
        if auto:
            assert proc.returncode == 0 and frames == list(range(11)), frames
            assert requests == ['slow', 'ask', 'tool', 'cut', 'ok', 'long', 'slow'], requests
        if idle:
            assert proc.returncode == -15 and not requests and not frames
            assert max(children) == 0
        if auto or idle:
            assert first is not None and first <= 1, first
            assert len(samples) >= 3 and max(samples)*1024 <= 300_000_000
            assert max(children) <= 1 and binary.stat().st_size <= 50_000_000
