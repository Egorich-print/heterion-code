"""Capture real hc-gpui window states against a loopback SSE fixture (macOS only).

Never talks to external providers. Requires a normal release build first:
    netac-cargo build --locked --release -p hc-gpui
    python3 scripts/visual-preview.py
"""
import ctypes
import json
import os
import re
import subprocess as sp
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parent.parent
BINARY = ROOT_DIR / 'target' / 'release' / 'hc-gpui'
MEDIA = ROOT_DIR / 'docs' / 'media'
SUGGESTION_TEXT = 'Опиши структуру рабочего каталога и назначение ключевых файлов.'

requests_seen = []
user_prompts = []
user_turn_count = 0
statuses = []
state_lock = threading.Lock()


def osa(script, timeout=8):
    p = sp.run(['osascript', '-e', script], capture_output=True, text=True, timeout=timeout)
    return p.returncode == 0, p.stdout.strip()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        if self.path != '/v1/chat/completions':
            self.send_error(404)
            return
        length = int(self.headers.get('Content-Length', '0'))
        body = json.loads(self.rfile.read(length))
        global user_turn_count
        with state_lock:
            requests_seen.append(body)
        last = body['messages'][-1]
        is_tool = last.get('role') == 'tool'
        with state_lock:
            if not is_tool:
                user_turn_count += 1
                user_prompts.append(str(last.get('content', '')))
            turn_no = user_turn_count

        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream; charset=utf-8')
        self.send_header('Connection', 'close')
        self.end_headers()

        def send(delta, finish=None):
            frame = {'choices': [{'index': 0, 'delta': delta, 'finish_reason': finish}]}
            raw = ('data: ' + json.dumps(frame, ensure_ascii=False) + '\n\n').encode('utf-8')
            self.wfile.write(raw)
            self.wfile.flush()

        try:
            if is_tool:
                answer = (
                    'Нашёл SYNTHETIC_MARKER в src/fixture.rs. Политика разрешила поиск без '
                    'вопроса, путь остался внутри рабочего корня. Поток и завершение хода — штатные.'
                )
                words = answer.split(' ')
                for i in range(0, len(words), 5):
                    send({'content': ' '.join(words[i:i + 5]) + (' ' if i + 5 < len(words) else '')})
                    time.sleep(0.03)
                send({}, 'stop')
                self.wfile.write(b'data: [DONE]\n\n')
            elif turn_no >= 3:
                args = json.dumps({
                    'path': 'preview.md',
                    'content': '# Проверка разрешений\nТекст записывается только после вашего согласия.\n',
                }, ensure_ascii=False)
                send({
                    'tool_calls': [{
                        'index': 0,
                        'id': 'call_preview_write',
                        'type': 'function',
                        'function': {'name': 'write_file', 'arguments': args},
                    }],
                }, 'tool_calls')
                self.wfile.write(b'data: [DONE]\n\n')
            elif turn_no == 2:
                send({'content': 'Поток оборван посередине ответа — проверяем состояние ошибки.'})
                return
            else:
                args = json.dumps({'query': 'SYNTHETIC_MARKER'}, ensure_ascii=False)
                send({
                    'tool_calls': [{
                        'index': 0,
                        'id': 'call_preview_search',
                        'type': 'function',
                        'function': {'name': 'search', 'arguments': args},
                    }],
                }, 'tool_calls')
                self.wfile.write(b'data: [DONE]\n\n')
        except (BrokenPipeError, ConnectionResetError):
            pass


def window_geometry(pid):
    ok1, pos = osa(f'tell application "System Events" to tell first process whose unix id is {pid} to get position of window 1')
    ok2, size = osa(f'tell application "System Events" to tell first process whose unix id is {pid} to get size of window 1')
    if not (ok1 and ok2):
        return None
    nums1 = [int(x) for x in re.findall(r'\d+', pos)]
    nums2 = [int(x) for x in re.findall(r'\d+', size)]
    if len(nums1) < 2 or len(nums2) < 2:
        return None
    return nums1[0], nums1[1], nums2[0], nums2[1]


def raise_window(pid):
    for _ in range(4):
        osa(f'tell application "System Events" to tell first process whose unix id is {pid} to set frontmost to true')
        time.sleep(0.25)
        ok, front = osa(f'tell application "System Events" to get frontmost of first process whose unix id is {pid}')
        if ok and front == 'true':
            return True
    return False


def shot(pid, out_path):
    geom = window_geometry(pid)
    if not geom:
        raise RuntimeError('window geometry unavailable')
    x, y, w, h = geom
    with tempfile.TemporaryDirectory(prefix='hc-visual-') as tmp:
        raw = Path(tmp) / 'screen.png'
        raise_window(pid)
        sp.run(['screencapture', '-x', '-o', str(raw)], check=True, timeout=20)
        info = sp.run(['sips', '-g', 'pixelWidth', str(raw)], capture_output=True, text=True, check=True).stdout
        pixel_w = int(re.findall(r'pixelWidth:\s*(\d+)', info)[0])
        ok, bounds = osa('tell application "Finder" to get bounds of window of desktop')
        logical_w = [int(v) for v in re.findall(r'\d+', bounds)]
        ratio = max(1, round(pixel_w / logical_w[2]))
        out_path.parent.mkdir(parents=True, exist_ok=True)
        sp.run([
            'sips', '-c', str(h * ratio), str(w * ratio),
            '--cropOffset', str(y * ratio), str(x * ratio),
            str(raw), '--out', str(out_path),
        ], capture_output=True, check=True, timeout=20)
    return (x, y, w, h)


class CGPoint(ctypes.Structure):
    _fields_ = [('x', ctypes.c_double), ('y', ctypes.c_double)]


def mouse_click(x, y):
    cg = ctypes.CDLL('/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics')
    cf = ctypes.CDLL('/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation')
    cg.CGEventCreateMouseEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint32, CGPoint, ctypes.c_uint32]
    cg.CGEventCreateMouseEvent.restype = ctypes.c_void_p
    cg.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
    cf.CFRelease.argtypes = [ctypes.c_void_p]
    point = CGPoint(float(x), float(y))
    down = cg.CGEventCreateMouseEvent(None, 1, point, 0)
    up = cg.CGEventCreateMouseEvent(None, 2, point, 0)
    if not down or not up:
        raise RuntimeError('failed to allocate CGEvent mouse click')
    cg.CGEventPost(1, down)
    time.sleep(0.06)
    cg.CGEventPost(1, up)
    cf.CFRelease(down)
    cf.CFRelease(up)


def paste_and_submit(pid, text):
    # Paste via Cmd+V physical key code (layout-independent), caller restores clipboard.
    sp.run(['pbcopy'], input=text.encode('utf-8'), check=True)
    raise_window(pid)
    ok, _ = osa('tell application "System Events" to key code 9 using command down')
    if not ok:
        raise RuntimeError('Cmd+V paste event failed')
    time.sleep(0.15)
    ok, _ = osa('tell application "System Events" to key code 36', timeout=8)
    if not ok:
        raise RuntimeError('Return key event failed')


def wait_for(predicate, timeout, label):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.05)
    raise RuntimeError(f'timeout waiting for {label}; statuses={statuses!r}, requests={len(requests_seen)}')


def main():
    if not BINARY.is_file():
        raise SystemExit(f'build release binary first: {BINARY}')
    samples = []
    proc = None
    stderr_lines = []
    original_clipboard = sp.run(['pbpaste'], capture_output=True).stdout

    with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as httpd, tempfile.TemporaryDirectory(prefix='hc-visual-root-') as root:
        src = Path(root) / 'src'
        src.mkdir()
        (src / 'fixture.rs').write_text('pub const SYNTHETIC_MARKER: u64 = 42;\n', encoding='utf-8')
        threading.Thread(target=httpd.serve_forever, daemon=True).start()

        env = {k: v for k, v in os.environ.items() if not k.startswith(('HC_', 'HETERION_ROUTER_'))}
        env.update(
            HC_PROVIDER='openai-compatible',
            HC_BASE_URL=f'http://127.0.0.1:{httpd.server_port}/v1',
            HC_API_KEY='visual-fixture-key',
            HC_MODEL='fixture/agent-128k',
            HC_ROOT=root,
            HC_METRICS='1',
        )
        proc = sp.Popen([str(BINARY)], env=env, cwd=root, stdout=sp.DEVNULL, stderr=sp.PIPE, text=True)

        def read_stderr():
            for line in proc.stderr:
                stderr_lines.append(line.strip())
                if line.startswith('hc_metrics status='):
                    with state_lock:
                        statuses.append(line.strip().split('status=')[1])

        def monitor():
            while proc.poll() is None:
                out = sp.run(['ps', '-o', 'rss=', '-p', str(proc.pid)], capture_output=True, text=True).stdout.strip()
                if out.isdigit():
                    samples.append(int(out))
                time.sleep(0.1)

        threading.Thread(target=read_stderr, daemon=True).start()
        threading.Thread(target=monitor, daemon=True).start()

        try:
            deadline = time.monotonic() + 30
            geom = None
            while time.monotonic() < deadline:
                geom = window_geometry(proc.pid)
                if geom and 'first_frame_ms' in '\n'.join(stderr_lines[-20:]):
                    break
                time.sleep(0.2)
            if not geom:
                raise RuntimeError(f'window did not appear; stderr={stderr_lines[-15:]}')
            _, bounds_s = osa('tell application "Finder" to get bounds of window of desktop')
            bparts = [int(v) for v in re.findall(r'\d+', bounds_s)]
            logical_h = bparts[3] - bparts[1] if len(bparts) == 4 else 900
            win_w, win_h = 1120, min(820, max(680, logical_h - 90))
            osa(f'tell application "System Events" to tell first process whose unix id is {proc.pid} to set position of window 1 to {{50, 40}}')
            osa(f'tell application "System Events" to tell first process whose unix id is {proc.pid} to set size of window 1 to {{{win_w}, {win_h}}}')
            time.sleep(0.6)
            geom = window_geometry(proc.pid) or geom

            empty_path = MEDIA / 'window-dark.png'
            gx, gy, gw, gh = shot(proc.pid, empty_path)
            print('shot empty:', empty_path, (gx, gy, gw, gh), flush=True)

            # Click the first suggestion card in the empty-state card, then submit with Enter.
            # Verified against server-captured request content below.
            click_x = gx + 370
            click_y = gy + 425
            mouse_click(click_x, click_y)
            time.sleep(0.4)
            debug_dir = ROOT_DIR / 'target' / 'qa'
            debug_dir.mkdir(exist_ok=True)
            shot(proc.pid, debug_dir / 'after-suggestion-click.png')
            ok, _ = osa('tell application "System Events" to key code 36')
            if not ok:
                raise RuntimeError('Return after suggestion click failed')
            try:
                wait_for(lambda: len(requests_seen) >= 1, 10, 'suggestion submitted to fixture server')
            except RuntimeError:
                shot(proc.pid, debug_dir / 'after-suggestion-enter-failed.png')
                raise
            first_prompt = requests_seen[0]['messages'][-1]['content']
            if first_prompt != SUGGESTION_TEXT:
                raise RuntimeError(f'suggestion click mismatch: got {first_prompt!r}, expected {SUGGESTION_TEXT!r}')
            print('suggestion click verified:', first_prompt, flush=True)

            wait_for(lambda: statuses.count('done') >= 1, 15, 'turn 1 done')
            time.sleep(0.4)
            flow_path = MEDIA / 'window-dark-flow.png'
            shot(proc.pid, flow_path)
            print('shot flow:', flow_path, flush=True)

            # Click inside composer input to guarantee focus before typing (layout-independent).
            gx, gy, gw, gh = window_geometry(proc.pid) or (gx, gy, gw, gh)
            mouse_click(gx + 520, gy + gh - 42)
            time.sleep(0.15)
            paste_and_submit(proc.pid, 'Проверка обрыва потока SSE')
            wait_for(lambda: user_turn_count >= 2 and statuses.count('failed') >= 1, 10, 'cut scenario failed status')
            assert user_prompts[1] == 'Проверка обрыва потока SSE', user_prompts[1]
            print('turn 2 cut verified:', user_prompts[1], flush=True)
            time.sleep(0.4)

            gx, gy, gw, gh = window_geometry(proc.pid) or (gx, gy, gw, gh)
            mouse_click(gx + 520, gy + gh - 42)
            time.sleep(0.15)
            paste_and_submit(proc.pid, 'Покажи подтверждение записи файла')
            wait_for(lambda: user_turn_count >= 3 and 'approval_requested' in statuses, 10, 'approval requested status')
            assert user_prompts[2] == 'Покажи подтверждение записи файла', user_prompts[2]
            time.sleep(0.5)
            approval_path = MEDIA / 'window-dark-approval.png'
            shot(proc.pid, approval_path)
            assert not (Path(root) / 'preview.md').exists(), 'unapproved file must not be written'
            print('shot approval:', approval_path, '(unapproved file absent: verified)', flush=True)

            osa(f'tell application "System Events" to tell first process whose unix id is {proc.pid} to set size of window 1 to {{900, 640}}')
            time.sleep(0.4)
            small_path = ROOT_DIR / 'target' / 'qa' / 'window-small-approval.png'
            shot(proc.pid, small_path)
            print('shot small 900x640 QA frame:', small_path, flush=True)

            # Small-window QA frame was for clipping/layout verification; restore large frame.
            osa(f'tell application "System Events" to tell first process whose unix id is {proc.pid} to set size of window 1 to {{1120, 820}}')
            time.sleep(0.4)

            rss_peak_mib = max(samples, default=0) / 1024
            print(f'RSS sampled peak: {rss_peak_mib:.1f} MiB; binary bytes: {BINARY.stat().st_size}', flush=True)
            print('statuses observed:', statuses, flush=True)

            # Clean quit via physical Cmd+Q (layout-independent), sidebar Exit, then AX close button.
            raise_window(proc.pid)
            osa('tell application "System Events" to key code 12 using command down')
            try:
                rc = proc.wait(timeout=8)
                method = 'Cmd+Q physical key'
            except sp.TimeoutExpired:
                gx, gy, gw, gh = window_geometry(proc.pid) or (gx, gy, gw, gh)
                mouse_click(gx + 60, gy + gh - 29)
                try:
                    rc = proc.wait(timeout=8)
                    method = 'sidebar Exit click'
                except sp.TimeoutExpired:
                    raise_window(proc.pid)
                    ok, _ = osa(f'tell application "System Events" to tell first process whose unix id is {proc.pid} to click button 1 of window 1')
                    if not ok:
                        raise RuntimeError('macOS window close button click failed')
                    rc = proc.wait(timeout=10)
                    method = 'macOS window close button'
            print(f'clean quit via {method}, exit code: {rc}', flush=True)
        finally:
            sp.run(['pbcopy'], input=original_clipboard, check=False)
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except sp.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)


if __name__ == '__main__':
    main()
