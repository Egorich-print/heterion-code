# Hermes Desktop (Nous Research)

> **Референс:** `NousResearch/hermes-agent`, каталог `apps/desktop` — «native desktop app for
> Hermes Agent… Same agent, same skills, same memory as the CLI and gateway» (`apps/desktop/README.md`).
> **Как опознан:** официальный сайт `hermes-agent.nousresearch.com/desktop`; отдельный путь
> `apps/desktop` в монорепо с `package.json` `name: hermes / productName: Hermes`; владелец
> Nous Research, MIT (GitHub API).
> **Отброшенные двойники:** (а) **Hermes IDE** (`hermes-ide.com`, BSL 1.1) — «desktop console for
> coding agents from any vendor»: оркестратор чужих агентов (Claude Code, Codex, OpenCode), своей
> петли агента нет; (б) **`fathah/hermes-desktop`** (14.7k★, TypeScript) — сторонний компаньон
> «Hermes One» для того же Hermes Agent, то есть ядро всё равно upstream.

## 1. Что это и на чём сделано

**факт.** Три авторитета: Electron владеет машиной (процессы, fs/git, окна, обновления), renderer — опытом, Python-backend — работой (сессии, инструменты, вызовы модели, стриминг). Renderer не ходит в Node напрямую, только через узкий типизированный мост (`apps/desktop/AGENTS.md`).

**факт.** Стек: Electron 44 + TypeScript/React renderer (Vite), `engines.node >= 26` (`apps/desktop/package.json`; Electron 44 — из `BUILDING.md`). Бэкенд — Python 3.14; в бандле лежат pinned CPython + uv + готовое дерево зависимостей + Node/npm и managed tools (`BUILDING.md`, «Payload contents»). Сборки: `bundled` (локальный рантайм), `store`, **`light` — «a remote-only client without Python or a local agent»**.

**факт.** Вес: репозиторий 1.63 ГБ, 268 698★ / 61 252 форка / 54 459 открытых issue на 2026-12-06 (GitHub API). Установщики в GitHub Releases не публикуются (assets = 0) ⇒ размер дистрибутива **не измерено**. RSS в простое **не измерено**; процессов заведомо ≥3 (Electron main, renderer, Python gateway) плюс воркеры и платформенные сайдкары (`scripts/perf/README.md`).

**факт.** Замеры UI их же харнессом (`apps/desktop/scripts/perf/baseline.json`, darwin-arm64, prod): холодный старт spawn→driver **984 мс**, DOM interactive **324 мс**; в примечании — «~1.0 s» на тёплом кэше V8, свежий профиль +~400 мс.

## 2. Петля агента

**факт.** Ход пользователя — `agent/conversation_loop.py::run_conversation`: вызов модели, диспетчер инструментов, retry/fallback, компрессия, post-turn хуки (docstring). Фасад `agent/turn_facade.py` добавляет межпроцессный turn-lease и liveness-watchdog.

**факт.** Раунд инструментов — `agent/turn_tool_round.py`: валидация/обрезка/дедуп вызовов, затем **запись раунда в хранилище ДО side effect** («Persist-before-execute is a durability invariant: resume must see the executed block if a destructive tool restarts Hermes»), затем исполнение, guardrail-halt и компрессия после результатов. Вердикт: `continue` → следующий вызов API, `break` → конец хода, `return`.

**факт.** Решение «что дальше» принимает серверный цикл, не UI: «Agent behavior lives behind the gateway, never reimplemented in React» (`apps/desktop/AGENTS.md`).

**факт.** Ошибка инструмента не роняет ход: тело ошибки обрезается до 2048 символов для модели (8192 в лог) (`tools/registry.py`); есть `turn_tool_validation`, `arg_coercion`, счётчик `truncated_tool_call_retries`. Служебные (`memory`, `todo_list`, `skill_manage`, `session_search`) гасят строку прогресса (`turn_tool_round.py`).

## 3. Инструменты и разрешения

**факт.** Реестр: модуль при импорте вызывает `registry.register()` со схемой, handler'ом, toolset и check-функцией; 38 встроенных модулей в `_TOOL_MODULES`, ≈267 Python-файлов в `tools/` (`tools/registry.py`). Набор: терминал, файлы/патчи/поиск, браузер (CDP и `browser_use`), computer_use, исполнение кода, `delegate_task`, todo, memory, skills, поиск по сессиям, web, vision, генерация картинок/видео, TTS, cron, kanban, коннекторы, превью, управление процессами.

**факт.** Разрешения трёхступенчатые: (1) **floors** — необсуждаемые блоки (hardline, `sudo -S` с паролем в stdin, пользовательские `approvals.deny` globs) срабатывают **до** yolo и `mode: off`; (2) вердикт вспомогательной LLM о риске; (3) вопрос человеку. Есть per-session `/yolo`, постоянный allowlist, авто-approve для cron (`approval/__init__.py`, `approval/floors.py`, `approval/context.py`).

**факт.** Отказ recoverable: дочерний агент получает `deny` и продолжает (`agent/subagents/config.py`). Записи в память и скиллы идут через отдельный write-approval и проверку «угроз» в контенте (`approval/__init__.py`: `write_approval`, `threat_patterns`).

## 4. Контекст и память

**факт.** Два компрессора: локальный `ContextCompressor` с `compression_attempts` и нативная серверная компрессия OpenAI Responses (`context_management.compaction`, порог 200k, локальный триггер держится на 8192 токена ниже) — `agent/native_compaction.py`.

**факт.** Микро-компрессия (сворачивание старых пар в один summary-маркер) **выключена по умолчанию**: каждый проход переписывает префикс промпта и убивает prompt-cache провайдера (`agent/micro_compaction.py`). Кэш-план и учёт разрывов — `agent/prompt_caching.py`, `record_cache_break`.

**факт.** Память — `MemoryManager`, веер хуков по провайдерам; одновременно разрешён только **один** внешний провайдер («tool-schema bloat, conflicting backends») плюс встроенный (`agent/memory_manager.py`). Поиск по прошлым сессиям: FTS5 + LLM-суммаризация (README).

## 5. Сессии и состояние

**факт.** Сессии — дерево по `parent_session_id`; продолжение после компрессии — ребёнок сессии с `end_reason == "compression"`, распознаётся при чтении, а не по маркеру в ребёнке; там же импорт («adoption») цепочки из чужого хранилища (`persistence/conversation/lineage.py`).

**факт.** Сообщение пользователя durable уже на отправке: `prompt.submit` сначала пишет сессию и user-row, ход подхватывает эту строку; renderer-состояние — лишь кэш серверной правды (`apps/desktop/AGENTS.md`). Turn-lease переживает рестарт (тот же файл, `turn_facade_lease`).

**факт.** Параллельность: gateway крутит ходы в executor-потоках, идентичность сессии — через `contextvars`, а не env (иначе гонка и «опасная команда без approval», GHSA-96vc-wcxf-jjff) (`approval/context.py`).

## 6. Субагенты

**факт.** `delegate_task` поднимает дочерний `AIAgent`: свежая беседа, свой `task_id`, toolsets родителя минус заблокированные детям, сфокусированный system-prompt (цель — первый user-turn). Родитель видит только вызов делегирования и summary, не промежуточные шаги (`agent/subagents/spawn.py`).

**факт.** Дефолты: до 10 параллельных детей, глубина 1, wall-clock таймаута по умолчанию **нет** (зависание ловит heartbeat-монитор), опасные команды детям **auto-deny** (`agent/subagents/config.py`). Опциональная изоляция git-worktree: `<repo>/.worktrees/subagent-<id>`, ветка `hermes-subagent/<id>`, грязная работа архивируется в `refs/hermes/archive/<tree>` (`agent/subagents/worktree.py`).

## 7. Расширяемость

**факт.** Плагины по видам (memory-, model-provider-, context-engine-, image-gen-провайдер, платформы, cron) через ABC + хуки + `ctx`; жёсткое правило «plugins never touch core»: плагин не правит `run_agent.py`/`gateway/run.py`, а расширяет **общий** интерфейс (`plugins/AGENTS.md`).

**факт.** Скиллы: `SKILL.md` с frontmatter (`name`, `description`, `platforms`, `metadata.hermes.*`), два каталога — `skills/` (включены) и `optional-skills/` (ставятся по требованию); стандарт — `description` ≤ 60 символов (`skills/AGENTS.md`). MCP — конфиг, security-слой, OAuth-callback в Electron, сессионные MCP-серверы (`hermes_cli/mcp_config.py`, `gateway/session_local_mcp.py`).

**факт.** Цена расширяемости видна в дереве: `plugins/`, `plugin-catalog/`, `optional-skills/`, 38 tool-модулей и MCP — четыре пересекающихся способа добавить одну возможность.

## 8. UI/UX

**факт.** Чат — домашняя поверхность; панели (preview, files, review, terminal) прикреплены к задаче и переживают скрытие; настройки, Command Center, Cron, Profiles, Agents — оверлеи, возвращающие на прежний маршрут. Принципы: «flat, not boxed», «tokens, not literals», «intent before automation» (инструмент не открывает панели сам), «immediate feedback» (оптимистичная отрисовка + видимый откат) (`apps/desktop/DESIGN.md`).

**факт.** Возможности окна: стриминг вывода инструментов, side-by-side превью, файловый браузер, голос, шорткат скриншота чужого окна в композер (`apps/desktop/README.md`). Дизайн-система проверяема: страница `#/design-system` рендерит токены и примитивы из того же CSS, `scripts/check` падает на устаревших таблицах (`DESIGN.md`).

## 9. Что забрать (мнение)

1. **Persist-before-execute.** Писать раунд tool-call до side effect. Цена: одна транзакция на раунд
   + схема «ход/раунд»; выигрыш — корректный resume после падения destructive-инструмента.
2. **Три ступени разрешений:** необсуждаемые floors → вердикт о риске → вопрос. Цена: разбор
   shell-команд; брать не все ≈24 детектора из `approval/detection/`, а hardline + deny-globs + allowlist.
3. **Дефолты субагентов:** глубина 1, лимит 10, без таймаута + heartbeat, auto-deny. Цена низкая:
   конфиг + монитор зависаний.
4. **Обрезка тел ошибок** (2048 → модели, 8192 → в лог) плюс валидация и дедуп tool-call. Цена почти
   нулевая, экономит контекст на каждом сбое.
5. **Компрессия, дружелюбная к prompt-cache:** микро-сворачивание выключено по умолчанию, разрывы
   кэша — метрика. Цена: учёт префиксов и регрессионный тест на кэш.
6. **Таксономия UI:** чат-дом + прикреплённые панели + оверлеи-задачи, «one action, one home». Цена —
   дисциплина дизайна GPUI, рантайм не нужен.
7. **Дерево сессий с детьми-компрессиями.** Цена: `parent_session_id` + `end_reason` в схеме и
   правила резолва при чтении.

## 10. Что не забирать (мнение)

- **Electron + React + bundled CPython + Node.** Три рантайма и payload с Python/uv/Node прямо
  противоречат бюджету «один бинарь ≤ 50 МБ, без Node/Python». Они сами держат `light`-вариант без локального агента — признание, что бандл тяжёлый.
- **38 tool-модулей и 267 файлов в `tools/`.** Широта вместо связности; ядру на старте достаточно 8–12.
- **Самосовершенствующаяся память и скиллы с «периодическими nudge».** Неограниченный фоновой расход
  и трудно проверяемое поведение — не для стадии 0.
- **Шесть терминальных бэкендов, шесть мессенджеров, голос, видео.** Поверхность без оправдания
  в первой версии.
- **Монорепо 1.63 ГБ и 54k открытых issue.** Их процесс, не наша архитектура.

## 11. Источники

- https://github.com/NousResearch/hermes-agent — GitHub API (stars/forks/size/license/pushed_at) на 2026-12-06
- `apps/desktop/README.md`, `package.json`, `BUILDING.md`, `AGENTS.md`, `DESIGN.md`, `docs/canonical-gateway-protocol.md`
- `apps/desktop/scripts/perf/baseline.json`, `apps/desktop/scripts/perf/README.md`
- `agent/conversation_loop.py`, `agent/turn_facade.py`, `agent/turn_tool_round.py`, `agent/native_compaction.py`, `agent/micro_compaction.py`, `agent/memory_manager.py`
- `agent/subagents/spawn.py`, `agent/subagents/config.py`, `agent/subagents/worktree.py`
- `tools/registry.py`, `approval/__init__.py`, `approval/floors.py`, `approval/context.py`
- `persistence/conversation/lineage.py`
- `plugins/AGENTS.md`, `skills/AGENTS.md`, `hermes_cli/mcp_config.py`, `gateway/session_local_mcp.py`
- Двойники: https://hermes-ide.com/ (BSL 1.1, консоль чужих агентов); https://github.com/fathah/hermes-desktop (TS-компаньон, 14.7k★)
