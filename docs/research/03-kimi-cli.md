# Kimi CLI (Moonshot AI)

Пометки: **Факт** — проверяемо, ссылка на файл или документацию; **Мнение** — наше суждение.
Разбор последнего Python-выпуска: `MoonshotAI/kimi-cli`, коммит `9ab1286`, пакет 1.52.0.
Репозиторий **архивирован** (последний push 2026-09-22) и заменён на Kimi Code CLI
(`MoonshotAI/kimi-code`); successor не разбирался, см. §11.

## 1. Что это и на чём сделано
**Факт.** Python ≥3.12, CLI на Typer, asyncio, LLM-слой `kosong`, MCP через `fastmcp`, логи
`loguru`, сборка PyInstaller (`pyproject.toml:8-42`, `AGENTS.md`). Дистрибутив 1.52.0: macOS
arm64 — **64.9 МБ**, Windows x86_64 — 68.7 МБ, Linux x86_64 — **91.2 МБ** (release assets).
Процессы: базово один CLI; фоновая задача идёт отдельным процессом-воркером
(`src/kimi_cli/background/manager.py:147`); `kimi acp` и `kimi web` поднимают серверные
фронтенды (FastAPI/uvicorn в зависимостях). Масса кода: `soul/kimisoul.py` — 1963 строки,
`soul/toolset.py` — 1104, `ui/shell/prompt.py` — 83 КБ. RSS в простое и холодный старт:
публичных замеров в репозитории и документации нет — **не измерено**.
**Мнение.** 65–91 МБ против потолка 50 МБ — ×1.3–1.8 ещё без интерпретатора внутри.

## 2. Петля агента
**Факт.** `KimiSoul.run` (`kimisoul.py:659`): hook UserPromptSubmit → `_turn` → user-сообщение
в контекст → `_agent_loop`. `_agent_loop` (`kimisoul.py:937`): лимит шагов (**1000** по
умолчанию, `config.py:78`) → `StepBegin` → авто-компакция → чекпоинт → `_step` → разбор
исхода. Ход кончается на `no_tool_calls`; чистый отказ инструмента без фидбэка тоже кончает
ход, но только у корневого агента (`kimisoul.py:1305`). `_step` (`kimisoul.py:1111`):
уведомления → инъекции → нормализация истории → `kosong.step(..., on_message_part=wire_send)`
под tenacity-retry (экспонента 0.3–5 с, `max_retries_per_step=3`, `config.py:84`) → ожидание
всех результатов → рост контекста. Инструменты стартуют по мере стриминга и идут параллельно:
`asyncio.gather(..., return_exceptions=True)` (`packages/kosong/src/kosong/__init__.py:173,222`).
Ошибка инструмента — значение `ToolReturnValue.error(...)`, не исключение (`tools/utils.py:50-51`);
цикл продолжается. Ошибки API делятся на retryable (`kimisoul.py:114`) и восстанавливаются
переподключением (`kimisoul.py:1660`). Против зацикливания — напоминание при повторе
идентичного вызова, затем принудительный стоп хода (`soul/toolset.py:118-161`). Пользователь
может вклиниться в ход очередью `steer` (`kimisoul.py:622`) — она форсирует ещё один шаг.

## 3. Инструменты и разрешения
**Факт.** Набор (`agents/default/agent.yaml`): Agent, AskUserQuestion, SetTodoList, Shell,
TaskList/TaskOutput/TaskStop, ReadFile, ReadMediaFile, Glob, Grep, WriteFile, StrReplaceFile,
SearchWeb, FetchURL, EnterPlanMode, ExitPlanMode. Shell: таймаут 60 с по умолчанию, foreground
≤5 мин, background ≤24 ч и обязательное описание (`tools/shell/__init__.py:22-58`); вывод
режется до 50 000 символов и 2000 на строку (`tools/utils.py:50-51`). ReadFile — окно по
строкам, максимум 1000 строк за вызов (`tools/file/read.py:16,28-44`); Grep — ripgrep.
Подтверждение — объект: инструмент зовёт `approval.request(sender, action, description,
display)` (`soul/approval.py:200`). Авто-одобрение при `yolo`/`afk` или если `action` уже в
сессионном allow-списке (`approval.py:262,370`). Иначе запрос уходит в рантайм и ждёт ответа
с фидбэком; отказ возвращает `ToolRejectedError` с подсказкой (`approval.py:82-102`).
Режимы: `--yolo/-y/--yes/--auto-approve`, `--afk` (авто-одобрение плюс автозакрытие
AskUserQuestion), print подразумевает `--afk` (`docs/en/reference/kimi-command.md:89,121-124`).
Plan mode оставляет read-only инструменты и разрешает правку лишь файла плана
(`tools/file/plan_mode.py:18-45`, `docs/en/guides/interaction.md:32`). **Песочницы нет**: в
`src/kimi_cli` ноль упоминаний sandbox/seatbelt/bwrap/landlock (grep по дереву); барьер —
таймаут и подтверждение.

## 4. Контекст и память
**Факт.** История — append-only журнал `context.jsonl` с записями `_system_prompt`,
`_checkpoint`, usage (`soul/context.py:20-135`); восстановление — проигрывание файла. Токены —
из usage провайдера (`kimisoul.py:1267`), неоценённый хвост — по символам
(`soul/compaction.py:48`). Авто-компакция при 85% окна либо `tokens + 50 000 ≥ max_context`
(`config.py:88,92`, `compaction.py:60-78`). `SimpleCompaction` сохраняет последние 2 сообщения
user/assistant, остальное пересказывает одним вызовом LLM без инструментов и срезает thinking
(`compaction.py:110-145`); есть ручная `/compact` с инструкцией. Кэш префикса только
провайдерный: `cache_control: ephemeral` в адаптере Anthropic
(`packages/kosong/src/kosong/contrib/chat_provider/anthropic.py:292,339,354`) и
`prompt_cache_key` у Kimi (`chat_provider/kimi.py:98`); своего пула префиксов нет. Между
сессиями переносится только файловое: AGENTS.md в промпте (`KIMI_AGENTS_MD`), скиллы из
каталогов, история через resume. Постоянной памяти нет — запрос «Memory System» открыт
(issue #1283).

## 5. Сессии и состояние
**Факт.** `~/.kimi/sessions/<hash каталога>/<session-id>/{context.jsonl, wire.jsonl,
state.json}` (`docs/en/configuration/data-locations.md`). `wire.jsonl` — событийный лог для UI,
реплея и обрезки (`wire/file.py:117-124`); `state.json` — состояние (`session_state.py:12,28`).
Возобновление: `--continue`, `-r <id>`, `/sessions`; состояние возвращает yolo/afk,
сессионные allow, plan mode, инстансы субагентов, доп. каталоги (`docs/en/guides/sessions.md:63-78`).
Форк и undo — обрезка wire и context по номеру хода (`session_fork.py:97,172,215`), `/fork`,
`/undo`. Параллельные сессии — разные каталоги; web-UI держит несколько вкладок
(`docs/en/reference/kimi-web.md`). Блокировок на общий каталог не найдено (глубже не проверено).

## 6. Субагенты
**Факт.** Инструмент `Agent` создаёт инстанс по типу (`coder`, `explore`, `plan`) или
возобновляет по `agent_id` (`tools/agent/description.md:3-17`). Изоляция: свой `Context` и
каталог `session/subagents/<agent_id>/` с wire и контекстом (`subagents/store.py`, `AGENTS.md`).
Родитель видит **только финальное сообщение** — так в промпте субагента
(`agents/default/coder.yaml:5-8`), результат берётся из последнего assistant-сообщения
(`subagents/runner.py:158`). Глубина 1: `Agent` исключён из инструментов субагента
(`coder.yaml:19-25`). Набор ограничен `allowed_tools`/`exclude_tools` (`coder.yaml:9-18`),
модель переопределяется (`tools/agent/description.md:15`). Фон: `run_in_background` до 1 ч,
`max_running_tasks=4` (`config.py`, BackgroundConfig), отдельный процесс-воркер; подтверждение
субагента всплывает в корневом UI с меткой источника (`approval.py:90`).

## 7. Расширяемость
**Факт.** MCP: `fastmcp`, `kimi mcp add/list/remove/auth`, ad-hoc `--mcp-config-file`;
подключение отложенное, в начале хода (`kimisoul.py:962`, README). Хуки — 13 событий
(PreToolUse, PostToolUse, PostToolUseFailure, UserPromptSubmit, Stop, StopFailure, SessionStart/End,
SubagentStart/Stop, PreCompact, PostCompact, Notification): JSON в stdin, поведение по коду
выхода или JSON, таймаут 30 с fail-open (`docs/en/customization/hooks.md:25-78`,
`hooks/events.py`). Скиллы — `SKILL.md` с frontmatter, каталоги `~/.kimi/skills`,
`~/.agents/skills`, проектные; `/skill:<name>`; потоковые скиллы из mermaid/d2
(`skill/__init__.py`). Плагины (beta): `plugin.json` объявляет исполняемые инструменты
(`docs/en/customization/plugins.md:11`). Агенты — YAML с `extend`, инструменты по import path,
реестр субагентов (`agentspec.py`). Провайдеры: `kimi`, `openai_legacy`, `openai_responses`,
`anthropic` (`llm.py:33-36`); конфиг `~/.kimi/config.toml`.

## 8. UI/UX
**Факт.** Ядро отдаёт события в `Wire` (31 класс в `wire/types.py`: TurnBegin, StepBegin,
ApprovalRequest/Response и т. д.), фронтенды только потребляют: shell, print, ACP, web (`ui/`).
Shell TUI: prompt-toolkit плюс rich, статус-бар, режим шелла `Ctrl-X`, plan mode `Shift-Tab`,
бейдж плана (`docs/en/guides/interaction.md:12,38-47`). Диффы в подтверждениях: панель собирает
хунки и рендерит превью с бюджетом строк (`ui/shell/visualize/_approval_panel.py:19-92`).
Фоновые задачи — браузер с превью вывода (`ui/shell/task_browser.py:167-179`). Print-режим:
`text` и `stream-json` (JSONL) на вход и выход (`docs/en/customization/print-mode.md:55-80`).
Реплей сессии из wire (`ui/shell/replay.py:17,73`).

## 9. Что забрать
**Мнение**, по убыванию ценности:
1. **Wire как единственный контракт ядра и UI** — 31 тип событий плюс версия протокола, один core на ratatui/GPUI/мобильный. Цена: спека и serde ≈1–1.5 тыс. строк Rust, «UI не зовёт домен».
2. **Подтверждение как объект с очередью и источником** — `request(sender, action, description,
   display)`, pending-реестр, метка «от субагента», фидбэк в отказе. Цена средняя.
3. **Компакция «сводка + хвост из 2 сообщений»** с порогом 85%/50k. Цена низкая: один промпт,
   счётчик токенов из usage провайдера, вызов без инструментов.
4. **Чекпоинты в журнале и откат к ним** — маркеры в append-only файле, поворот файла при revert. Цена средняя: формат журнала, семантика отката в UI; даёт «перемотать и иначе».
5. **Субагент глубины 1** — белый список инструментов и возврат только финального сообщения.
   Цена средняя: отдельное хранилище контекста и контракт результата; рекурсия исключена.
6. **Оконное чтение файлов и обрезка вывода в инструменте** — offset/limit, 1000 строк, 50k символов, ripgrep. Цена низкая, экономия контекста сразу.

## 10. Что не забирать
**Мнение**, с причиной:
- **Python + PyInstaller как база.** 65–91 МБ бандла и интерпретатор против бюджета «≤50 МБ,
  ≤1 с, без Python в контуре».
- **Сессионный allow по строке действия** (`"run command"`, `approval.py:262`): одобрив одну
  команду, пользователь одобряет все команды сессии; нужен matcher по префиксу или каталогу.
- **Компакция в синтетическое user-сообщение** (`compaction.py:139-145`): теряется структура
  вызовов инструментов, сводка неотличима от слов пользователя; лучше типизированный дайджест.
- **Plan mode, вшитый в душ через перепривязку инструментов** (`kimisoul.py:409-465`):
  UI-состояние и права смешаны в объекте на 1963 строки; у нас это политика инструментов.
- **Web-UI на FastAPI со сборкой Node** в базовом контуре: нарушает «без Node»; только
  отдельным опциональным пакетом.

## 11. Источники
- https://github.com/MoonshotAI/kimi-cli (коммит `9ab1286`, пакет 1.52.0, архивирован);
  релиз https://github.com/MoonshotAI/kimi-cli/releases/tag/1.52.0
- Код: `pyproject.toml`, `AGENTS.md`, `README.md`; `src/kimi_cli/soul/{kimisoul, approval,
  compaction, context, toolset}.py`; `src/kimi_cli/tools/{shell, file, utils.py}`;
  `src/kimi_cli/agents/default/{agent, coder}.yaml`; `src/kimi_cli/subagents/{runner, store}.py`;
  `src/kimi_cli/background/manager.py`; `src/kimi_cli/wire/{types, file}.py`;
  `src/kimi_cli/ui/shell/visualize/_approval_panel.py`;
  `packages/kosong/src/kosong/{__init__.py, contrib/chat_provider/anthropic.py}`.
- Документация: `docs/en/guides/{interaction, sessions}.md`,
  `docs/en/customization/{hooks, plugins, print-mode}.md`,
  `docs/en/configuration/data-locations.md`, `docs/en/reference/{kimi-command, kimi-web}.md`.
- Замена: https://github.com/MoonshotAI/kimi-code и https://moonshotai.github.io/kimi-code/en/guides/migration; открытый запрос памяти — https://github.com/MoonshotAI/kimi-cli/issues/1283
