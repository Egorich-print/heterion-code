# Qoder (Alibaba)

> Факт — проверяемо по ссылке, «мнение» — наше суждение. Продукт не устанавливался: старт, RSS и число процессов не замерены.

## 1. Что это и на чём сделано

**Факт.** Это семейство, а не один продукт: десктоп-приложение «Qoder» (выделен из Quest-режима IDE, v0.1.0 от 27.08.2026), Qoder IDE (с августа 2025), плагин JetBrains и CLI [1][2][3]. Документация прямо говорит: «Qoder» и «Qoder IDE» — два параллельных продукта с раздельными историей и памятью [1].

**Факт.** CLI — нативный standalone-бинарь: манифест релиза помечает сборки `"runtime": "bun"`, а Windows-вариант `"node-sea"` оставлен как legacy [4]. npm-путь (`@qoder-ai/qodercli`) сохранён «для совместимости», требует Node ≥ 20 и работает медленнее [5].

**Факт (замерено 2026-12-06, CLI 1.1.106).** macOS/arm64: архив 83 658 058 B (~79.8 МиБ), распакованный tar с заголовками — 190 883 840 B (~182 МиБ) [4]; npm-пакет — `unpackedSize` 92 759 318 B, 237 файлов [6]. Десктоп-приложение: ≥ 500 МБ на диске [7]. RSS в простое, холодный старт, число процессов — **не измерено**.

**Не проверено.** На чём построен Qoder IDE: документация редактор не называет, сторонний обзор это фиксирует [8]. Слово «native» в гайде [7] — формулировка вендора, а не доказательство отсутствия Electron.

## 2. Петля агента

**Факт.** Цикл из пяти шагов: принять запрос → спланировать следующий шаг → вызвать инструмент → учесть результат → продолжить или закончить; повтор до завершения, лимита `--max-turns` или ручного прерывания [9]. Отдельного планировщика нет — «что дальше» решает модель на каждом шаге [9].

**Факт.** Ошибка инструмента не роняет ход: результат возвращается в контекст и цикл продолжается; для неудачи есть отдельное событие хука `PostToolUseFailure` [9][10].

**Факт.** Режимы: interactive, Plan, Goal, Scheduled, `/loop`, Workflow (мультиагент), Headless `-p` [11]. Plan — «рабочее состояние, а не политика разрешений»: read-only, совместим с любым режимом, но вход и выход по инициативе агента требуют подтверждения даже в YOLO [12].

**Факт.** В десктопе та же петля, но задача — объект: цель → план → инструменты → проверка → ревью диффа перед keep/commit [1]. В бете Forge задача с ясной целью и низким риском идёт сразу в разработку, а вопросы собираются «карточками» [3].

## 3. Инструменты и разрешения

**Факт.** Набор: файлы (чтение, запись, правка, каталоги), shell (в том числе фоном и «event monitor», где каждая строка лога — событие), grep/glob, web search и fetch, ноутбуки, список задач, ask-user, память, skills, subagents, worktrees, MCP-инструменты [13].

**Факт.** Проверка перед каждым вызовом, три исхода `allow/ask/deny`, фиксированный порядок: `deny`-правила → собственные проверки инструмента (опасные команды, чувствительные пути) → `ask`-правила → `allow` или авто-разрешение режима; конфиг сливается из 8 слоёв [14]. Режимы: `default`, `accept_edits`, `auto`, `bypass_permissions` (YOLO), `dont_ask` [14].

**Факт.** `ask` потребляется по-разному: TUI — вопрос, Headless — авто-deny, SDK — колбэк `canUseTool`, ACP/IDE — RPC `requestPermission` [14].

**Факт.** Доверие к каталогу: нестандартные режимы работают только в доверенном каталоге, иначе откат в `default`; в YOLO остаются защиты форм путей (`rm` рабочего каталога, дома или корня всё равно спрашивает), сетевые шары спрашивают всегда и без «запомнить» [14].

**Факт.** Изоляции уровня ОС в документации CLI нет: это модель подтверждений и доверия, а не песочница процесса [14]. В десктопе три режима (Ask every time, Auto approve, Full access) и отдельно статический, лёгкий и глубокий сканы кода [15].

## 4. Контекст и память

**Факт.** Два вида памяти: статическая (`~/.qoder/AGENTS.md`, `<project>/AGENTS.md`, `AGENTS.local.md`, `.qoder/rules/**/*.md`) и Auto-Memory — `MEMORY.md` с тематическими файлами в `~/.qoder/projects/<project>/memory/` [16]. Лимиты загрузки: AGENTS.md 24 КиБ на файл и 32 КиБ суммарно, rules 8 и 16 КиБ; излишек усекается и читается моделью по требованию [10].

**Факт.** Компакция автоматическая и по `/compact`; панель показывает разбивку по system prompts, system tools, skills, messages и other; компакция lossy, история задачи остаётся, решения и ссылки на файлы сохраняются «где возможно» [17].

**Факт.** Индексация кода: в облако уходят файлы для генерации векторов, «загруженные файлы уничтожаются после генерации», хранятся только векторы; лимит 100 000 файлов, автоиндексация при менее 10 000, исключения в `.qoderignore` [18].

**Факт.** Repo Wiki: сгенерированные страницы и knowledge cards в `.qoder/repowiki`, план в `wiki_plan.yaml`, инкрементальное обновление по коммитам, цитирование в задачах [19].

**Не проверено.** Управление кэшем префикса (TTL, переиспользование) в документации не описано.

## 5. Сессии и состояние

**Факт.** Сессия — `<session-id>.jsonl` плюс `state.json` в `~/.qoder/projects/<project>/`, изоляция по проекту, корень переопределяется `QODER_CONFIG_DIR` [20].

**Факт.** `-c` продолжает последнюю, `-r <id>` возобновляет, есть браузер сессий; `--fork-session` и `/branch` создают ветку вместо продолжения; `/export`, `--list-sessions`, `--delete-session`, `/rename` [20].

**Факт.** Параллельность — через git worktree: `--worktree <name>`, каталог `<repo>/.qoder/worktrees/<name>` с временной веткой, `.worktreeinclude` для файлов вида `.env`; чистые worktree удаляются, с изменениями остаются [21].

**Факт.** Agent Teams и cross-session messaging живут только внутри TUI-сессии: `resume` возвращает историю главного диалога, но не тиммейтов [22][23].

## 6. Субагенты

**Факт.** Субагент получает свою систему-промпт, allow/deny инструментов, MCP, модель, режим разрешений, лимиты и хуки; контекст и компакция изолированы; запуск параллельный, фоновый или в отдельном worktree [24]. Приоритет источников: BuiltIn → User → Project → Plugin → `--agents` [24].

**Факт.** Встроенные: `general-purpose`, `Explore` (read-only, лёгкая модель), `Plan` (read-only), `qoder-guide`, `statusline-setup` [25].

**Факт.** Agent Teams (beta, `QODER_AGENT_TEAMS=1`): главный агент создаёт `@researcher`, `@coder`, `@reviewer`, общий список задач с owner и status, координация через `SendMessage` [22].

**Факт.** Cross-session messaging (beta, только macOS и Linux): сессии слушают Unix-сокеты, реестр пиров, адресация по `@handle`, входящие по политике `accept|hold|refuse`, не более трёх сообщений подряд без ответа [23].

## 7. Расширяемость

**Факт.** MCP: STDIO и SSE, каталог «MCP Square» с установкой в один клик; инструменты MCP проходят ту же систему разрешений, что и встроенные [26].

**Факт.** Skills — каталог с `SKILL.md` (YAML `name` и `description` плюс markdown) в `~/.qoder/skills/` или `.qoder/skills/`; модель вызывает их сама; внутри Skill компилируется в специальный Command [27]. Commands лежат в `.qoder/commands`, вызов `/name` [27].

**Факт.** Plugins: `plugin.json` и маркетплейс, упаковывают скиллы, агентов, хуки и MCP [28]. Hooks: 29 событий (`PreToolUse`, `PreCompact`, `PostCompact`, `SubagentStart/Stop`, `PermissionRequest`, `WorktreeCreate` и другие) и 4 типа исполнения — `command`, `http`, `prompt` (отдельный вызов модели с ответом `{ok, reason}`), `agent` (субагент-валидатор); matcher exact, `|` или regex плюс `if` с glob по аргументам, есть `async` [29].

**Факт.** Agent SDK на TypeScript, Python и Java, плюс ACP для встраивания в редакторы [30].

## 8. UI/UX

**Факт.** Десктоп: Dock (Home, задачи, My Attention, Knowledge Base, Repo Wiki, Automations, Extensions, QBot), три зоны внутри задачи, процент контекста с разбивкой, ревью диффа, терминал, браузер, AppShot (скриншот и текст переднего окна), checkpoints и undo [1][31].

**Факт.** CLI TUI: статус-строка, `/tasks` для фоновых задач и субагентов, Shift+Tab для цикла режимов разрешений, Ctrl+Y для YOLO, vim-режим [32][14]; при Agent Teams список агентов выводится внизу разговора [22].

**Мнение.** В GPUI переносимы: панель контекста с категориями, список агентов со статусом (running, idle, waiting), единое дифф-ревью с keep/commit, чип режима разрешений у композера, монитор фоновых задач.

## 9. Что забрать

**Мнение.**
1. **Порядок решения о разрешении** (`deny` → проверки инструмента → `ask` → `allow`) и матрица «кто потребляет `ask`» (TUI, headless, SDK, IDE). Цена: низкая — enum и одна функция порядка, ~150 строк; даёт предсказуемость до набора инструментов.
2. **Доверенные каталоги и защиты форм путей** (откат в `default` вне доверенного каталога, `rm` корня и дома спрашивает даже в YOLO). Цена: средняя — нормализация путей на три ОС, ~300–500 строк.
3. **Панель контекста с разбивкой по категориям.** Цена: средняя — нужен учёт токенов по сегментам промпта, но иначе не показать, куда уходит окно.
4. **Хуки с блокировкой** (на старте только `command` и события `PreToolUse`, `PostToolUse`, `PreCompact`). Цена: средняя — stdin-JSON и коды выхода, spawn процессов; внешний shell в базовом контуре не обязателен.
5. **Worktree на задачу** (`--worktree`, `.worktreeinclude`, автоудаление чистых). Цена: средняя — git plumbing; самая дешёвая изоляция параллельных агентов без контейнеров.
6. **Память с байтовыми лимитами** (AGENTS.md → local → rules, усечение с чтением по требованию). Цена: низкая — рекурсивный поиск файлов и обрезка по размеру.
7. **Скилл «аудит собственного харнесса»** (Better Harness: где агент повторно спотыкается и что превратить в правило или скрипт [33]). Цена: низкая — промпт и скилл, кода почти нет.

## 10. Что не забирать

**Мнение.**
- **Облачный векторный индекс** — код покидает машину, пусть и «уничтожается после» [18]; для локального харнесса это нарушение инварианта. Взамен: локальный индекс или grep-first.
- **182 МиБ Bun-бинарь и npm-путь с Node** [4][6] — бюджет 50 МБ на бинарь и «без Node в базовом контуре».
- **Credits, тарифы моделей, QBot, Office-плагины, генерация изображений** [1] — коммерческая обвязка, а не механика харнесса.
- **Agent Teams, живущие только в TUI-сессии** (resume не возвращает тиммейтов) [22] — нам нужна возобновляемая оркестрация.
- **29 событий хуков сразу** [29] — широкая поверхность API без выгоды на старте; начинать с четырёх-пяти.
- **Смена формы продукта** (Quest выведен, «all-new Qoder» через год после IDE [3][34]) — это урок про цену переписывания, а не механика.

## 11. Источники

[1] https://docs.qoder.com/qoder/overview.md
[2] https://www.alibabacloud.com/product/qoder
[3] https://changelog.qoder.com/app.md (0.1.0 от 27.08.2026; Forge в 0.6.2)
[4] https://qoder-ide.oss-accelerate.aliyuncs.com/qodercli/channels/manifest.json ; https://qoder.com/install ; HEAD `qodercli-darwin-arm64.tar.gz` → Content-Length 83 658 058
[5] https://docs.qoder.com/cli/installation.md
[6] https://registry.npmjs.org/@qoder-ai/qodercli/latest
[7] https://docs.qoder.com/qoder/install-macos.md
[8] https://better-design.com/blog/qoder
[9] https://docs.qoder.com/cli/how-it-works.md
[10] https://changelog.qoder.com/cli.md (1.1.106 — лимиты контекста; 1.1.105 — компакция и фоновые задачи)
[11] https://docs.qoder.com/cli/working-modes.md
[12] https://docs.qoder.com/cli/plan-mode.md
[13] https://docs.qoder.com/cli/tools.md
[14] https://docs.qoder.com/cli/permissions.md
[15] https://docs.qoder.com/qoder/approval-and-sandbox.md
[16] https://docs.qoder.com/cli/memory.md
[17] https://docs.qoder.com/qoder/context-compaction.md
[18] https://docs.qoder.com/qoder/indexing.md ; https://docs.qoder.com/user-guide/indexing.md
[19] https://docs.qoder.com/qoder/repo-wiki.md
[20] https://docs.qoder.com/cli/sessions.md
[21] https://docs.qoder.com/cli/parallel-tasks.md
[22] https://docs.qoder.com/cli/agent-teams.md
[23] https://docs.qoder.com/cli/cross-session-messaging.md
[24] https://docs.qoder.com/cli/subagent.md
[25] https://docs.qoder.com/cli/builtins-reference.md
[26] https://docs.qoder.com/user-guide/chat/model-context-protocol.md ; https://docs.qoder.com/cli/mcp-servers.md
[27] https://docs.qoder.com/cli/Skills.md
[28] https://docs.qoder.com/cli/plugins.md ; https://docs.qoder.com/cli/plugins-reference.md
[29] https://docs.qoder.com/cli/hooks-reference.md
[30] https://docs.qoder.com/cli/sdk/overview.md ; https://docs.qoder.com/cli/acp.md
[31] https://docs.qoder.com/qoder/terminal-and-sandbox.md ; https://docs.qoder.com/qoder/app-snapshots.md
[32] https://docs.qoder.com/cli/interface.md
[33] https://docs.qoder.com/qoder/better-harness.md
[34] https://docs.qoder.com/release-notes/quest-retirement-notice ; https://docs.qoder.com/user-guide/quest/overview.md
