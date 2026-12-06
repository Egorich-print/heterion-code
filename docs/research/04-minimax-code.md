# MiniMax Code (харнесс, в котором выполняется этот документ)

Версия **3.1.24**, Electron **42.11.16**. Всё ниже — либо измерено на этой машине, либо прочитано
в файлах приложения; путь в `app.asar` означает файл внутри архива `/Applications/MiniMax Code.app/Contents/Resources/app.asar`.

## 1. Что это и на чём сделано (факт)

- Electron-приложение: `du -sh "/Applications/MiniMax Code.app"` → **887 MB**; внутри Frameworks **274 MB**, `app.asar` **382 MB**, `app.asar.unpacked` **93 MB** (`node-pty`), `Resources/resources` **137 MB** (dmg-фоны, NSIS-скрипты, `computer-use`).
- Архитектура двухслойная: UI (`dist/main`, `out`, `public`) + отдельный Node-сервис **`@mavis/local-runtime-v2`** внутри того же asar; в asar **28 071** файл и **488** пакетов верхнего уровня в `node_modules`.
- Версия Electron: `defaults read .../Electron Framework.framework/Versions/A/Resources/Info.plist CFBundleVersion` → `42.11.16`; версия приложения — `PlistBuddy Print :CFBundleShortVersionString` → `3.1.24`.
- Процессы: `ps -Ao pid,rss,pcpu,command | grep -i "MiniMax Code.app" | grep -v grep` → **10 процессов**: main, gpu-process, network utility, renderer, **node.mojom.NodeService** (сам агентский рантайм), второй node-utility (lease-watcher), audio, video_capture, crashpad — и ещё один node-utility для сетевого слоя.
- RSS: тот же `ps` с `awk` суммой → три сэмпла за ~10 с: **605.3 MB / 456.2 MB / 519.2 MB** (гуляет, потому что внутри идёт моя же сессия). Постоянная часть Electron ≈ **89 MB**: main 38.9, GPU 27.3, network 17.8, audio 2.2, video 1.8, crashpad 0.75 MiB. Session-driven: renderer **310 MiB**, node-рантайм **190.6 MiB**.
- Холодный старт — **не измерено**: условие задачи запрещает перезапускать приложение.
- Бандл-Python нет: `find ... -maxdepth 3 -iname "*python*"` пусто; `python3` на машине — `/opt/homebrew/bin/python3`, к приложению не относится. Node встроен в Electron (`--type=utility --utility-sub-type=node.mojom.NodeService`), не отдельный бинарь.

## 2. Петля агента (факт)

- Ядро цикла — сторонняя библиотека **`third_party/pi-mono` (pi-agent-core)**: решение о вызове инструмента в `packages/agent/src/agent-loop.ts` → `prepareToolCall` (цитируется в `app.asar:node_modules/@mavis/local-runtime-v2/docs/mcp-tool-search-disclosure-design.md:59,64`).
- Наш слой — `dist/service/turn-system/` (**165 файлов**): сборка Turn, каталог инструментов на ход (`local-turn-tool-catalog.ts`), трейсы. Состояние хода — `working-state`, `goal`, `plan`.
- Выбор следующего шага — за моделью: ответ → tool-calls → результаты → следующий запрос; планировщика шагов, который шёл бы за модель, нет.
- Ошибка инструмента возвращается как результат инструмента и уходит в следующий ход; жёсткие запреты не доходят до движка: `permission/decision/checkers.js` возвращает `{behavior:'deny', denyKind:'bypass-immune'}`.
- Есть режим **PTC** (parallel tool calls) на уровне сессии (`toolCallMode: ptc`), текст правил — `app.asar:.../assets/agents/_v2/PTC_TOOL_CALLS.md.hbs` (`docs/prompt-composition.md:187-191`): при включении `# Harness` перестаёт советовать «параллель много вызовов» напрямую и ссылается на раздел.

## 3. Инструменты и разрешения (факт)

- Набор (мой собственный tool-list в этой сессии): `read, write, edit, bash, grep, glob, web_fetch, web_search, task_*, skill, tool_search`; MCP/App-инструменты **не в списке**, а за `tool_search` (см. §4).
- Режим разрешений — поле `permissionMode` в `~/.minimax/config.yaml:163` = `bypassPermissions`. В бандле встречаются `bypassPermissions` (98×), `acceptEdits` (42×), `'plan'` (81×).
- `dist/service/permission/` (41 файл): `approval.service`, `decision/ask-gate`, `decision/checkers`, `decision/verdict-mapping`, `decision/sensitive-command-surface`, `decision/git-bash/git-bash-path-safety`, `decision/windows/delete-policy`, `decision/decision-attribution`. Комментарии `checkers.js`: жёсткие проверки рантайма **bypass-immune** (deny при любом режиме), «policy» под `default/auto` понижается до `ask`.
- Песочница: `dist/service/sandbox/` (18 файлов), бэкенды `backend/srt-macos.js`, `effective-policy`, `config-commit`, `ptc-store-files`.
- Отказ: `verdict-mapping` → `denyKind`; хук `PreToolUse` с `exit 2` блокирует вызов (`references/hooks.md:96-109`).

## 4. Контекст и память (факт)

- **Динамический output-бюджет + порог компакции** считает `@mavis/context-manager`: floor **16 384**, safety margin **2 048**; при окне 65 536 и maxTokens 32 768 срабатывание — **47 104** токена (резерв 18 432) (`app.asar:.../docs/dev/dynamic-compact-watermark/test-scenarios.md`, TS-2/TS-3).
- Два вида компакции — auto и manual; golden-фикстуры: `app.asar:@mavis/local-runtime-v2/fixtures/desktop-replay/{auto,manual}-compaction.golden.json`.
- **Прогрессивная выдача инструментов (zero-leak)**: если configured-MCP-инструментов > 64 или их схемы > порога окна, они не попадают ни в `tools`, ни в system prompt; остаются два постоянных — `tool_search` (regex + BM25, CJK n-gram) и `mcp_invoke` (`docs/mcp-tool-search-disclosure-design.md:30-39,84-102`). В моём контексте это видно как `<deferred-tool-catalog>`.
- **Инспектор** `dist/service/llm-context-inspector/` (12 файлов): запись реального запроса, `prefix-comparator` (сравнение префиксов = кэш), `storage/history-store`.
- **Memory V2**: `dist/service/memory-system/` (70 файлов) — файловое хранилище, recall на сессию, consolidation-tools; данные в `~/.minimax/memories`. Композит system prompt: handlebars-шаблоны `assets/agents/_v2/*.hbs` (coding/work/tui + `AGENT_CONTEXT.md.hbs`) с переключаемыми слоями (`runtimeRules/instructions/environment/memory/skills`) — `docs/prompt-composition.md:93-130`.

## 5. Сессии и состояние (факт)

- Сессии: `~/.minimax/v2/sessions/YYYY/MM/DD` — **5086** файлов `.jsonl`; индекс/состояние — `v2/sqlite/runtime-state.sqlite` (+ -wal), каталог **4.8 GB**. Формат jsonl описан в `app.asar:.../docs/dev/jsonl-file/test-scenarios.md`.
- Форки: `dist/service/session-system/fork/` (5 файлов) — `display-boundary`, `side-history-boundary` (побочная история), `data-capability`; перенос сессии — `session-handoff/` (34 файла).
- Параллельные задачи: `background-task` (30) + `background-bash` (17), **113 863** записи в `~/.minimax/background-tasks` (`ls | wc -l`); отдельный node-процесс-«арендатор» (`--eval` kill-watcher) убивает дочерние PID при разрыве с родителем.

## 6. Субагенты (факт)

- Инструмент `task` создаёт дочернюю сессию (`task-child`), которая рендерится из собственного файла роли: `explore`, `worker`, `verifier` + `AGENT_CONTEXT.md.hbs` (`docs/prompt-composition.md:3-13,22-41`).
- Область ограничена ролью: Explore read-only и отдаёт `ROLE_MISMATCH`, если ему подсунули ревью; Worker — владение файлами; Verifier пишет артефакты только в назначенный temp.
- Заморозка: при создании Task сохраняются definition, модель, capability-ceiling и `promptSnapshot`; восстановление не перечитывает `agent.md` (`docs/prompt-composition.md:60-64`).
- Параллелизм: `subagent.maxConcurrentPerSession: 100` (`~/.minimax/config.yaml:164-165`), приём — `subagent-concurrency-admission.js`, телеметрия — `subagent-telemetry.js`.
- Результат возвращается родителю через рантайм (не сообщением в UI), плюс `subagent-result.js` в `service/review`.

## 7. Расширяемость (факт)

- **Skills**: `~/.minimax/.builtin-skills` — **36** встроенных, `~/.minimax/skills` — **11** пользовательских, плюс skills внутри плагинов; загрузка по требованию через инструмент `skill` (в моём списке скиллов 60+ записей, тело грузится вызовом).
- **Plugins**: `~/.minimax/plugins/<name>/` — `plugin.json`, `servers.mcp.json`, `server.js` (Node), `skills/`, `agents/`; на машине 5 плагинов. `dist/service/plugin-system` и `plugin-extension` — по 106 файлов.
- **MCP**: `~/.minimax/mcp.json` (2977 B), `mcp-runtime-names.json` (33 KB), `mcp-oauth/`, `dist/service/mcp` (42 файла).
- **Hooks**: `~/.minimax/hooks.json` (пользователь) и `<project root>/.minimax/hooks.json` (проект); события `SessionStart, SessionEnd, UserPromptSubmit, PreToolUse, PermissionRequest, PostToolUse, SubagentStart, SubagentStop, Stop, PreCompact, PostCompact`; обработчик — внешняя команда, `timeout` 1–10 с (`references/hooks.md:12-13,76-90`). Движок — `dist/service/hook` (8 файлов), конфиг — `hook-config` (9).
- Прочее: Mini Apps (`miniapp` 54), extensions, `~/.minimax/agents` (14), cron (31), channel-system (185).

## 8. UI/UX (факт)

- Панели: `sidebar-sections`, `sidebar-tools`, `props-panel`, `pin`, `canvas`, `miniapp-launchpad`; темы — `appearance-cache`, схемы `mcode-appearance`.
- Диффы и ревью — отдельные сервисы: `write-review` (gate + item-review), `review` (27 файлов, аннотации поверх изменений), `merge-request` (31). В UI правка показывается диффом в карточке инструмента.
- Планы: `service/plan` (11 файлов) + `questionnaire` (28) — план оформляется как опросник; `askUser: {goalPolicy: auto, planPolicy: auto}` (`config.yaml:170-172`).
- Computer use: `dist/main/modules/local-runtime/computer-use/` (`cua-permissions.js`, `component-permissions.js`) + `service/computer-use` (21).
- В моей сессии: карточки вызовов, FilePanel/Browser, режим плана, «system-reminder» вместо скрытых полей — всё это подаётся в тот же поток текста.

## 9. Что забрать (мнение, с ценой в Rust/GPUI)

1. **Формула компакции** `reserve = max(16 384, dynamicCap) + 2 048`, порог = окно − резерв. Цена **S**: чистая функция + тест, ~50 строк, ноль зависимостей.
2. **Прогрессивная выдача инструментов** (`tool_search` + `invoke`, zero-leak). Цена **M**: BM25 и CJK n-gram в Rust — 1–2 недели; можно стартовать с точного/префиксного поиска по именам.
3. **Замороженный prompt-снимок субагента** + `ROLE_MISMATCH` для отказов по роли. Цена **S**: сериализация конфига роли в начало сессии.
4. **Форк как граница отображения** (копия истории до точки + метка side-history, общий префикс для кэша). Цена **S–M**: append-only журнал + индекс.
5. **Verdict-движок разрешений** (hard-deny bypass-immune → ask-gate → policy) как чистый крейт без Node. Цена **M**: правила и path-safety для POSIX, их набор — 1–2 недели.
6. **llm-context-inspector**: запись реального запроса и сравнение префиксов. Цена **S**: уже нужен для своих замеров, даёт доказательства вместо веры.

## 10. Что не забирать (мнение, причина)

- **Electron + asar + 488 npm-пакетов.** 887 MB на диске и 456–606 MB RSS против бюджета «≤50 MB бинарь, ≤300 MB RSS». Причина — платформа, а не настройки.
- **Node-сервис рантайма в отдельном процессе** (190 MiB в этой сессии). Прямо нарушает «без Node в базовом контуре»; перенос его API в Rust всё равно переписывает всю логику.
- **Хуки как внешние shell-команды** (spawn на каждое событие, `timeout` 1–10 с). В нашем контуре хуки должны быть нативными колбэками; JSON-схему можно сохранить для совместимости, процесс — нет.
- **Mini Apps / canvas / ppt-preview / miniapp-launchpad.** Тянут внутри приложения полноценный веб-рендерер и React-поверхность; для терминального и GPUI-клиента цена выше пользы.
- **Memory V2 (70 файлов) с LLM-консолидацией.** Слишком дорого для стадии 0; проще файловая память с ручным захватом.
- **channel-system (185 файлов) и quota-auto-resume.** Это SaaS-обвязка (биллинг, квоты, каналы), к ядру харнесса не относится.

## 11. Источники

- Измерения: `ps -Ao pid,rss,pcpu,command | grep -i "MiniMax Code" | grep -v grep`; `du -sh "/Applications/MiniMax Code.app"` и по подкаталогам; `defaults read .../Electron Framework.framework/Versions/A/Resources/Info.plist CFBundleVersion`; `PlistBuddy` по `Info.plist`; `find`/`ls` по `Contents/Resources`; разбор заголовка `app.asar` (python3, `struct`+`json`).
- Файлы: `/Applications/MiniMax Code.app/Contents/Resources/app.asar` → `node_modules/@mavis/local-runtime-v2/{dist/service, docs/prompt-composition.md, docs/mcp-tool-search-disclosure-design.md, docs/dev/dynamic-compact-watermark/test-scenarios.md, docs/dev/jsonl-file/test-scenarios.md}`.
- Конфиг: `~/.minimax/config.yaml:163` (permissionMode), `:164-165` (subagent), `:170-172` (askUser); `~/.minimax/mcp.json`; `~/.minimax/v2/sqlite`, `~/.minimax/v2/sessions`.
- Документация в поставке: `~/.minimax/.builtin-skills/minimax-code-product/references/hooks.md:12-13,76-90`.
