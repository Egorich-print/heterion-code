# OpenAI Codex CLI

Снимок: `openai/codex` @ `4a7cc49a2350e06aed1fcda8125a043bc18ed36b` (2026-12-06), локальный
sparse-clone `codex-rs/` + `docs/`. Все пути ниже — от корня репозитория. Пометки:
**факт** — проверено по коду/документу, **мнение** — наше суждение, **не проверено** — данных нет.

## 1. Что это и на чём сделано

- **факт.** Rust-workspace `codex-rs/` из 131 крейта (`ls -d codex-rs/*/`), члены перечислены в `codex-rs/Cargo.toml`.
- **факт.** Бинари одного workspace: `codex` (`cli/Cargo.toml:9`), `codex-tui` (`tui/Cargo.toml:8`), `codex-exec` (`exec/Cargo.toml:8`), `codex-linux-sandbox` (`linux-sandbox/Cargo.toml:2`).
- **факт.** Мультиколл-бинарь: `argv[0]`-диспетчер выдаёт один и тот же exe ещё как `apply_patch` и `codex-linux-sandbox` через симлинки (`arg0/src/lib.rs:1-40`).
- **факт.** Release-профиль: `lto="thin"`, `codegen-units=4`, `strip=false` — символы срезаются уже на упаковке (`Cargo.toml:680-689`).
- **факт.** Дистрибуция: curl-инсталлер, npm `@openai/codex` (JS-шим `codex-cli/bin/codex.js`), brew cask, статический musl-бинарь для Linux (`README.md:38-64`).
- **не проверено.** Размер бинаря, RSS в простое, холодный старт: замеров в репо нет, единственный бенч — `codex --help` (`cli/e2e_benches/codex_help.rs`). Сами не собирали.
- **факт.** Объём кода (наш `find|wc -l`): `core` 299 928 строк, `tui` 576 698, `cli` 31 496.
- **факт.** TUI не владеет ядром: он JSON-RPC клиент `app-server` (`tui/src/app_server_session.rs:1-5`, `app-server/src/lib.rs:1234-1255`). Автозапуск требует общего фонового сервера по AF_UNIX, `--no-daemon` — встроенный режим (`tui/src/daemon_startup.rs:1-5`, `app-server-daemon/README.md:1-12`).

## 2. Петля агента

- **факт.** Ядро петли — `run_turn` (`core/src/session/turn.rs:228`). Модель на каждый sampling отвечает либо вызовами функций, либо текстом; вызов исполняется, его вывод уходит в следующий запрос, чистый текст завершает ход (`turn.rs:214-227`).
- **факт.** Отмена — `tokio_util::sync::CancellationToken` (`turn.rs:152`); два независимых токена: хода и инструментов (`turn.rs:3180-3182`), плюс «граница семплирования» `SamplingInterrupt` (`turn.rs:3239`).
- **факт.** Прерывание кооперативное: если стрим умеет — шлётся `ResponseInterrupt::Drain` и ответ доигрывается; иначе `TurnAborted` (`turn.rs:3283-3290`, `3395-3410`).
- **факт.** Несколько вызовов из одного ответа исполняются параллельно (`core/src/tools/parallel.rs:1-35`, `AbortOnDropHandle`).
- **факт.** Ошибка инструмента не убивает ход: `FunctionCallError{RespondToModel, FailedBeforeExecution, Blocked, Fatal}` (`tools/src/function_call_error.rs:5-16`); отказ и нарушение политики возвращаются модели как текст результата (`core/src/tools/registry.rs:203`, `tools/events.rs:418-476`).
- **факт.** Стриминг — SSE к Responses API через `eventsource_stream` (`core/src/client.rs:111-112`); поток плана парсится отдельно (`turn.rs:2823-2826`).

## 3. Инструменты и разрешения

- **факт.** Каталог: `apply_patch`, `shell`/`exec_command`/`write_stdin`, `update_plan`, `view_image`, `get_context_remaining`, `new_context`, `request_user_input`, `request_permissions`, MCP и multi-agent (`core/src/tools/handlers/`; имена: `apply_patch_spec.rs:19`, `shell_spec.rs:48,75,125`, `plan_spec.rs:43`, `view_image.rs:80`).
- **факт.** Оболочка — «унифицированный exec»: долгоживущий процесс с `session_id`, куда модель дописывает через `write_stdin` (`handlers/unified_exec.rs:1-30`).
- **факт.** Патчи — свой формат с Lark-грамматикой (`*** Begin Patch`, `*** Update File:`), а не unified diff (`apply-patch/src/parser.rs:1-30`), с потоковым парсером (`apply-patch/src/streaming_parser.rs`).
- **факт.** Песочница: macOS — Seatbelt с `(deny default)` (`sandboxing/src/seatbelt_base_policy.sbpl:8`); Linux — bubblewrap + seccomp через привилегированный хелпер (`sandboxing/src/linux.rs:153`, `linux-sandbox/src/seccomp.rs`); Windows — отдельный слой (`sandboxing/src/windows.rs`).
- **факт.** Разрешения — три независимые оси: `SandboxPolicy{DangerFullAccess, ReadOnly{network_access}, …}` (`protocol/src/protocol.rs:1273`), `AskForApproval{UnlessTrusted, OnRequest, Granular, Never}` (`:1186`), ответ `ReviewDecision{Approved, ApprovedForSession, ApprovedExecpolicyAmendment, …}` (`:4674`).
- **факт.** Правила — Starlark-политика с префиксным матчингом команд и решением `prompt-user`, требующим свежего ответа человека (`execpolicy/src/error.rs:1-16`, `app-server/README.md:1-8`).
- **факт.** Эскалация в рантайме — `request_permissions` и `with_additional_permissions`/`require_escalated` (`handlers/request_permissions.rs:92`, `protocol.rs:1213-1215`).
- **факт.** При `Never` запрос не показывается, а сразу возвращается модели как ошибка (`protocol.rs:1206-1208`).

## 4. Контекст и память

- **факт.** Компакция — подсистема: локальная суммаризация (`core/src/compact.rs:1-70`, лимит сообщения 20 000 токенов `:70`), удалённая v2 (`compact_remote_v2.rs`) и «token-budget» вариант, который не суммаризирует, а ставит новое окно (`compact_token_budget.rs:14-24`).
- **факт.** Триггеры: pre-sampling до записи нового ввода (`turn.rs:1775`), авто/вручную (`CompactionTrigger`), и обязательная компакция при смене модели по несовпадению compaction-хэша (`turn.rs:1808-1819`).
- **факт.** Модель сама спрашивает остаток и просит новое окно: `get_context_remaining` (`handlers/get_context_remaining_spec.rs:12`), `new_context` (`new_context_window_spec.rs:10-14`).
- **факт.** Вывод инструментов обрезается на входе в историю по token-limit (`core/src/tools/registry.rs:327-338`).
- **факт.** Кэш префикса подсказывается серверу как `prompt_cache_key` (`core/src/client.rs:803`).
- **факт.** Между сессиями переносится не только rollout: загрузчик `AGENTS.md` (`core/src/agents_md.rs`) и крейт «memories» (`memories/`, `ext/memories`).

## 5. Сессии и состояние

- **факт.** История — append-only JSONL с прозрачным zstd (`.jsonl.zst`) (`rollout/src/compression.rs:63,93`).
- **факт.** Индекс — SQLite (`rollout/src/state_db.rs:21-28`) плюс `session_index.jsonl` с файловой блокировкой (`rollout/src/session_index.rs:1-32`).
- **факт.** Возобновление читает хвост без полного парсинга: `reverse_jsonl_scanner.rs`, `seekable_reader.rs`; в TUI — отдельный picker (`tui/src/resume_picker.rs`).
- **факт.** Запись защищена `writer_lock.rs`; обслуживание и метрики — `maintenance.rs`, `persistence_metrics.rs`.
- **факт.** Форк — режим `FullHistory` с копией истории родителя (`core/src/tools/handlers/multi_agents/spawn.rs:90-157`).

## 6. Субагенты

- **факт.** Namespace `multi_agent_v1`: `spawn_agent`, `send_input`, `wait`, `close_agent`, `resume_agent` (`handlers/multi_agents_spec.rs:14`, файлы в `handlers/multi_agents/`).
- **факт.** Модель по умолчанию наследуется; override берётся из каталога моделей, не более `MAX_SPAWN_AGENT_MODEL_OVERRIDES = 16` (`agent/child_config.rs:25`).
- **факт.** `wait` зажимает таймаут в `[MIN_WAIT_TIMEOUT_MS, MAX_WAIT_TIMEOUT_MS]` (`handlers/multi_agents/wait.rs:106`); статусы — `agent/status.rs`, реестр — `agent/registry.rs`.
- **факт.** Есть роли (`core/src/agent/role.rs`, крейт `agent-roles`) и отдельная шина сообщений между агентами (`agent-message-board-*`).

## 7. Расширяемость

- **факт.** MCP первоклассный: клиент `rmcp-client`, крейт `codex-mcp`, инструменты `mcp__*` (`core/src/tools/handlers/mcp.rs:841`); MCP-элицитации проходят через гейт подтверждений (`protocol.rs:1225`).
- **факт.** Хуки — 14 событий, включая `PreToolUse`, `PostToolUse`, `PermissionRequest`, `PreCompact` (`hooks/src/lib.rs:29-45`).
- **факт.** Скиллы (`skills/`), плагины (`plugin-host`, `core-plugins`, `plugin-archive-verification`), маркетплейс (`cli/src/marketplace_cmd.rs`).
- **факт.** Кастомные провайдеры — `ModelProviderInfo{name, base_url, env_key, …}`, OpenAI-совместимый API (`model-provider-info/src/lib.rs:152-176`); из коробки ollama/lmstudio (`ollama/`, `lmstudio/`).
- **факт.** Конфиг — крейты `config`/`config-schema`, `config.toml` + override через `-c`.
- **не проверено.** Полный набор полей конфига: `docs/config.md` в репо описывает только хуки, остальное — на developers.openai.com, локально не сверяли.

## 8. UI/UX

- **факт.** Стек — ratatui + crossterm, причём crossterm свой форк (`Cargo.toml:705`, `tui/Cargo.toml:89,102`); в `tui/Cargo.toml` 111 записей зависимостей.
- **факт.** Диффы — `tui/src/diff_render.rs:1-30`: unified-дифф с номерами строк, гуттером `+/-`, подсветкой синтаксиса, темо-зависимыми фонами и hard-wrap по ширине.
- **факт.** Подтверждения — отдельные вью в bottom pane: `ExecApprovalRequest`, `ApplyPatchApprovalRequest`, `McpElicitationApprovalRequest`, `PermissionsApprovalRequest` (`tui/src/app.rs:29-36`).
- **факт.** Поток текста — markdown со стримингом (`markdown_stream.rs`, `markdown_render/`); план — отдельный вид turn-item (`turn.rs:2823-2826`).
- **факт.** Один app-server обслуживает и десктоп, и мобильные клиенты (`app-server-daemon/README.md:4-8`).
- **мнение.** Для GPUI главный урок: рисовать события протокола, а не состояние ядра.

## 9. Что забрать

1. **Граница `Op`/`EventMsg` между ядром и UI** (`protocol/src/protocol.rs:702,1537`). Цена: 2–3 дня на enum, каналы, сериализацию; зато TUI, GPUI и мобильный компаньон живут на одном ядре без форков.
2. **Отказ как данные, а не как исключение** — `SandboxPolicy × AskForApproval × ReviewDecision`, отказ уходит модели текстом (`protocol.rs:1273,4674`; `tools/registry.rs:203`). Цена: 1–2 дня; окупается тестами разрешений без терминала.
3. **Кооперативная отмена по границам** — отдельный токен инструментов и `Drain` (`turn.rs:3289-3410`). Цена: средняя, зависит от того, умеет ли наш провайдер прерывать стрим; иначе fallback на `TurnAborted`.
4. **Инструменты бюджета, видимые модели** — `get_context_remaining` и `new_context` (`get_context_remaining_spec.rs:12`, `new_context_window_spec.rs:10-14`). Цена: ~100 строк и схема; снимает половину нужды в эвристиках компакции.
5. **Свой патч-формат с потоковым парсером** (`apply-patch/src/parser.rs:1-30`, `streaming_parser.rs`). Цена: 3–5 дней на парсер и аппликатор; модель не переписывает контекст, патч применяется по мере стрима.
6. **JSONL+zstd и обратный сканер для мгновенного resume** (`rollout/src/compression.rs`, `reverse_jsonl_scanner.rs`). Цена: 2–3 дня; append-only, crash-safe, чтение хвоста без полного парса.
7. **Декларативные префиксные правила с `prompt-user`** (идея из `execpolicy`, `app-server/README.md:1-8`). Цена: 1–2 дня на мини-DSL; убирает хардкод «опасных команд».

## 10. Что не забирать

- **V8/deno ради code mode.** `code-mode-runtime` тянет `v8` и `deno_core_icudata` (`code-mode-runtime/Cargo.toml:23,32`). Причина: бюджет «бинарь ≤50 МБ, старт ≤1 с» этого не переживёт; наш эквивалент — параллельные tool-calls.
- **Фоновый app-server как норма.** `--no-daemon` здесь — обходной путь (`daemon_startup.rs:1-5`). Причина: бюджет «один core на терминал»; демон оставить опцией для мобильного клиента.
- **Дробление на 131 крейт.** Большая часть — продуктовая поверхность (`cloud-*`, `mxc-sandbox`, `realtime-webrtc`, `voice-host`, `agent-message-board-*`). Причина: копируя структуру, копируешь организацию, а не механику; нам хватит 8–12 крейтов.
- **Starlark как язык политики.** `execpolicy` компилирует `starlark` (`execpolicy/src/error.rs:1-16`). Причина: тяжёлая зависимость ради префиксного матчинга — идея ценна, интерпретатор нет.
- **Три реализации компакции** (local / remote v2 / token-budget + prev-model). `core/src/compact*.rs` — 8 файлов. Причина: это цена их серверной интеграции; на старте хватит одной суммаризации и одного «нового окна».
- **Слой песочницы Windows/MXC** (`sandboxing/src/windows_mxc.rs`, `mxc-sandbox`). Причина: вне нашего macOS-first скоупа.
- **Копирование `tui/src`** (577k строк, 111 зависимостей). Причина: это продукт, а не механика; GPUI-шелл должен остаться тонким.

## 11. Источники

- Репозиторий: https://github.com/openai/codex, коммит `4a7cc49a2350e06aed1fcda8125a043bc18ed36b` (2026-12-06); локальный sparse-clone `codex-rs/` + `docs/`.
- Код: `codex-rs/protocol/src/protocol.rs`, `core/src/session/turn.rs`, `core/src/compact*.rs`, `core/src/tools/{parallel,registry}.rs`, `rollout/src/*`, `sandboxing/src/*`, `linux-sandbox/src/seccomp.rs`, `apply-patch/src/{parser,streaming_parser}.rs`, `tui/src/{diff_render,app_server_session}.rs`, `hooks/src/lib.rs`.
- Документы в репо: `docs/config.md`, `docs/sandbox.md`, `docs/execpolicy.md`, `docs/skills.md` — все четыре только ссылаются на developers.openai.com.
- Внешняя документация https://developers.openai.com/codex **не открывалась** — утверждения из неё здесь отсутствуют.
