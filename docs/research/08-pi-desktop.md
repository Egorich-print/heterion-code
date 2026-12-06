# Pi Desktop — десктопный клиент харнесса Pi

> **Опознание (факт, 2026-12-06).** Движок «Pi» однозначен: `earendil-works/pi` (pi.dev), MIT, TypeScript, 125.8k★, npm `@earendil-works/pi-coding-agent` v1.8.0 — 24.0 МБ распакованного, Node ≥ 22.19. «Pi **desktop**» однозначно **не** опознан: под именем живут минимум шесть независимых GUI, три на почти одинаковых доменах `pi-desktop.com/.app/.dev` плюс `pi-gui.com`, авторы разные. Признак опознания движка: все, кроме Paseo, требуют установленный `pi` CLI либо встраивают его как runtime и читают его сессии/настройки. Поэтому §2–§8 — общий движок и самый массовый клиент `vastsa/PI-Desktop`; прочие — в таблице §1.

## 1. Что это и на чём сделано

**Факт.** Pi — «minimal, extensible agent harness» в терминале; интерфейсы: TUI, print/JSON-режим, RPC, TypeScript SDK (`docs/index.md`, `README.md`).

| Кандидат | Репозиторий / сайт | Стек | Лицензия | ★ | Дистрибутив |
|---|---|---|---|---|---|
| Pi (движок) | earendil-works/pi · pi.dev | TS, Node ≥22.19 | MIT | 125.8k | npm 24.0 МБ |
| Pi Desktop | FaqFirebase/pi-desktop · pi-desktop.com | Electron + React/TS | Apache-2.0 | 466 | релизов в API нет (alpha) |
| pi-gui | minghinmatthewlam/pi-gui · pi-gui.com | Electron | MIT | 1.5k | dmg 142.5 / AppImage 148.6 МБ |
| Pi Agent Desktop | DLYZZT/pi-desktop · pi-desktop.app | Electron, Node 22.x | Apache-2.0 | 374 | dmg 171.3 / AppImage 179.4 МБ |
| PI-Desktop | vastsa/PI-Desktop · pi-docs.aiuo.net | Electron UI + Rust `host-core` | LGPL-3.0 | 8.5k | dmg 131 / AppImage 157 / exe 117 МБ |
| Pi Desktop (macOS) | pi-desktop.dev | заявлен «native macOS», без Node | MIT | не снято | не проверено |
| Paseo | getpaseo/paseo · paseo.sh/pi | Expo/React Native + Node-сервер | Apache-2.0 | не снято | не проверено |

**Факт.** PI-Desktop: ядро — Rust-крейт `crates/host-core`, UI — Electron, JS-рантайм агента в `packages/agent-runtime`; в `Cargo.toml` — strip + LTO + 1 codegen unit дают бинарь **19.5 → 12.8 МБ** (macOS arm64). **Не проверено:** RSS в простое и холодный старт — публичных замеров нет.

## 2. Петля агента

**Факт** (`docs/how-pi-works.md#agent-loop`): сообщение → активная ветка → запрос (system prompt + ветка + инструменты + настройки модели) → стрим ответа с текстом и вызовами → запись ответа, исполнение каждого вызова, запись результатов = **ход (turn)**. Новый ход — если есть результаты/очередь, иначе конец запуска. Следующий шаг выбирает **модель**, харнесс исполняет.
**Факт** (`docs/usage.md`): `Enter` — steering после текущего ответа, `Alt+Enter` — follow-up после всей работы, `Escape` — abort с возвратом очереди в редактор.
**Факт** (ошибки): результаты инструментов пишутся в сессию; `src/core/output-guard.ts` и `truncate.ts` ограничивают объём; на `context-overflow` или ранний `stopReason:"length"` — **одна** попытка compact-and-retry (`docs/compaction.md`). Отказ инструмента — обычный результат хода, не падение.

## 3. Инструменты и разрешения

**Факт** (`src/core/tools/`): встроенные — `bash`, `powershell`, `read`, `write`, `edit`, `edit-diff`, `find`, `grep`, `ls`; пользовательские `!`-команды идут отдельным путём.
**Факт** (`docs/security.md`): подтверждения на каждый вызов **нет**; инструменты и расширения работают с правами ОС-процесса. Встроенный гейт один — **project trust** (наличие `.pi/settings.json|mcp.json|extensions|skills|prompts|themes`): решения в `~/.pi/agent/trust.json`, дефолт `defaultProjectTrust: "ask"`. Документ прямо говорит: trust и просмотр транскрипта **не являются границей безопасности**.
**Факт** (`docs/containerization.md`): границу даёт только внешняя среда — Docker, Docker Sandboxes (ключ остаётся на хосте), OpenShell (policy ФС/сеть/креды), Gondolin (micro-VM для tool-вызовов).
**Факт** (отказ): расширение возвращает `{block:true, reason}` на событии `tool_call` (`docs/extensions.md`), т.е. allow/deny — слой UI/расширения; pi-desktop.com заявляет правила allow/deny глобально и на workspace.

## 4. Контекст и память

**Факт** (`how-pi-works.md#context`): system prompt = базовые инструкции + контекстные файлы (`AGENTS.md`, `CLAUDE.md`, `AGENTS.override.md`); в запрос идут имена и описания скиллов, а **тело `SKILL.md` грузится по требованию**; prompt-шаблоны разворачиваются в сообщение.
**Факт** (`docs/compaction.md`): компакция при `contextTokens > contextWindow − reserveTokens` (16384), сохраняет хвост ~`keepRecentTokens` (20k), пишет `CompactionEntry` с `firstKeptEntryId`; повторная компакция начинает от прошлой границы; **оригинальные записи остаются в дереве**. Суммарные запросы **отключают запись prompt-кэша**; есть `cache-warmer.ts`/`cache-stats.ts`.
**Факт:** иной памяти нет — между сессиями живут только JSONL-сессии и состояние, которое расширение сохраняет через `pi.appendEntry()`.

## 5. Сессии и состояние

**Факт** (`how-pi-works.md#sessions`, `sessions.md`): сессия — **JSONL-дерево**, запись имеет id и ссылку на родителя; текущая запись задаёт активную ветку. Продолжение с ранней записи создаёт ветку в том же файле; `/fork`,`/clone` копируют историю в **новый** файл; при уходе с ветки Pi её суммаризует. Хранение `~/.pi/agent/sessions/` с группировкой по рабочей папке; `--no-session` — эфемерно; `/export` HTML/JSONL; `/share` gist/Radius.
**Факт (GUI):** pi-gui и PI-Desktop запускают сессию в отдельном git-worktree (`e2e-worktree-live`); pi-desktop.com — «каждая живая сессия = свой процесс агента» + Mission Control по проектам; pi-gui — fork из любого сообщения. **Не проверено:** сериализация параллельных записей в один JSONL.

## 6. Субагенты

**Факт:** в движке субагентов **нет** — README: «skips features like sub-agents and plan mode»; изоляция и делегирование — клиент или расширение.
**Факт:** PI-Desktop — «Delegate to Subagents» + параллельные Worker Sessions (README; e2e-тесты `e2e-subagents`, `e2e-subagent-models`, `e2e-subagent-parent-error`); Paseo — агенты создают worktrees, запускают других агентов и общаются между провайдерами. pi-gui — параллельные threads, но без иерархии родитель→ребёнок.

## 7. Расширяемость

**Факт** (`docs/extensions.md`): расширения — TypeScript-модули **внутри процесса Pi**; `registerTool`, `registerCommand`, события (вкл. `tool_call` и `project_trust`), `ctx.ui` (select/confirm/input/notify), свои TUI-компоненты, провайдеры, MCP-серверы. Цена — **полные права процесса**.
**Факт:** также skills (agentskills.io), prompt-шаблоны, темы, Pi-пакеты через npm/git, MCP (stdio + streamable HTTP, имена `mcp__<server>__<tool>`, управление `exposure`), «codemode»-скрипты.
**Факт (GUI):** PI-Desktop — пользовательские плагины (панели, views, widgets, tools, MCP, темы, фоновые сервисы) + маркетплейс; pi-desktop.com — браузер пакетов pi.dev/packages и галерея тем.

## 8. UI/UX

**Факт (общее у Electron-клиентов):** стриминг с блоками «thinking», лента tool-вызовов, инлайн-диффы, review-панель (stage по файлам, commit/push/PR), встроенный PTY-терминал, CodeMirror 6, дерево файлов с превью (код/картинки/PDF/HTML), `@`-упоминания, поиск по истории, очередь/steer, `Ctrl+P`/`⌘K`-палитра, worktree-сессии, уведомления о завершении фонового thread.
**Факт:** pi-desktop.com добавляет Quick Chat по глобальному хоткею, локальную диктовку (Moonshine/Whisper/Parakeet), дашборд токенов и редактор правил; PI-Desktop — трёхколоночный layout, Gen-UI-карточки, голос, LAN-webui, remote host.
**Мнение:** в GPUI переносима именно *раскладка* «тред + review-панель + терминал», а не Electron-виджеты; мобильному компаньону нужен только тред и approve/deny, без редактора.

## 9. Что забрать

1. **JSONL-дерево сессий + fork/clone.** Цена: типы «запись+родитель+id», рендер дерева, честная реконструкция контекста из ветки — ~2 дня на Rust.
2. **Компакция с двумя порогами и `firstKeptEntryId`.** Цена: вызов суммаризации, пересборка проекции, сохранение «сырых» записей; риск — расхождение оценки токенов.
3. **Скиллы: описание в промпте, тело по требованию.** Цена: сканер `SKILL.md`, инъекция name+description в system prompt, чтение файла как отдельного инструмента.
4. **Project trust как явный гейт до загрузки ресурсов проекта.** Цена: файл решений с каноническими путями и наследованием по родителям + диалог; без него чужая папка исполняет код на старте.
5. **allow/deny поверх события `tool_call`, а не внутри инструментов.** Цена: интерсептор вызовов, постоянные правила (глобально/на проект), карточка подтверждения; политика становится данными.
6. **Тонкий UI ↔ ядро по протоколу.** Цена: один RPC-контракт (события хода/токены/вызовы) на терминал (ratatui), GPUI и мобильный компаньон — этого требует бюджет брифа.

## 10. Что не забирать

- **Electron + Node ≥ 22 в базовом контуре.** 117–180 МБ дистрибутива и обязательный Node против «≤ 50 МБ, без Node/Python» (бриф); брать только UX-идеи.
- **Расширения внутри процесса с правами ОС.** В Pi это осознанный выбор, у нас ломает границу; нужен отдельный процесс/права по инструменту.
- **«Не спрашивать подтверждения» как дефолт.** Документ сам называет это не-границей; для мобильного approve/deny такой дефолт опасен.
- **TUI-first рендеринг и темы как ядро.** У нас GPUI; тащить терминальные компоненты (`pi-tui`) незачем — только модель событий.
- **Готовый субагентский оркестратор.** В движке его нет; копировать Worker Sessions/плагинные маркетплейсы — чужая продуктовая политика, не механика.

## 11. Источники

- Движок: https://github.com/earendil-works/pi · https://pi.dev — `docs/how-pi-works.md`, `docs/security.md`, `docs/sessions.md`, `docs/compaction.md`, `docs/extensions.md`, `docs/skills.md`, `docs/mcp.md`, `docs/containerization.md`, `docs/usage.md`, `src/core/tools/`
- npm-метаданные: https://registry.npmjs.org/@earendil-works/pi-coding-agent/latest
- PI-Desktop: https://github.com/vastsa/PI-Desktop · https://pi-docs.aiuo.net — `Cargo.toml`, `package.json`, `crates/host-core`, релиз v0.24.0
- https://pi-desktop.com/ (FaqFirebase/pi-desktop) · https://www.pi-gui.com/ (minghinmatthewlam/pi-gui) · https://pi-desktop.app/en/ (DLYZZT/pi-desktop) · https://www.pi-desktop.dev/
- Paseo: https://paseo.sh/pi · https://github.com/getpaseo/paseo
- Метаданные и размеры релизов: GitHub REST API (`/repos/...`, `/releases/latest`), снято 2026-12-06.
