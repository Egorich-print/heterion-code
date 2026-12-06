# OpenCode (anomalyco/opencode, v2.4.5)

Ветка `dev`, состояние на 2026-12-06; репозиторий переехал: `sst/opencode` отдаёт 301 на `anomalyco/opencode`.
Пометки: **факт** — проверяемо по файлу или документу, **мнение** — наше суждение.

## 1. Что это и на чём сделано

**факт** MIT, ~231 тыс. звёзд, 15 989 файлов: 7 080 `.ts`, 1 204 `.tsx`, 758 `.rs`, 1 909 `.mdx`. Bun 1.4.4, Turbo, oxlint.
**факт** Ядро — TypeScript + Effect 4.1.0 (`HttpApi`, `Schema`, `Layer`): `packages/protocol/package.json`,
`packages/server/package.json` (зависимости — только `effect` и свои пакеты; Hono в сервере нет, HTTP — из Effect).
Хранилище — SQLite через `bun:sqlite` + drizzle (`packages/core/AGENTS.md`). 40 адаптеров провайдеров (`packages/ai/src/providers/*`).
**факт** Вес: npm `@opencode/cli@2.4.5` — только шим, 8 175 B / 3 файла; `@opencode/cli-darwin-arm64@2.4.5` —
**235 846 961 B распакованных, 4 файла** (registry.npmjs.org, `dist.unpackedSize`). ~225 МиБ против нашего бюджета 50 МБ на бинарь.
**факт** Процессы в простое: клиент (TUI) + фоновый сервис-сервер + дети по требованию (PTY, MCP). `--standalone` процесс
не экономит: поднимается `<opencode> serve --stdio --port 0` отдельно, stdin — аренда жизни (`packages/cli-rs/docs/architecture.md`).
**не измерено** RSS в простое и холодный старт: стенд есть (`packages/desktop/perf/startup.bench.ts`, strobe), цифр в репозитории нет.

### Как разведены core и клиенты (главное для нас)

**факт** Власть разделена по предмету, а не по процессу (`specs/v2/README.md`):

| Слой | Чем владеет | Где |
| --- | --- | --- |
| `protocol` | HTTP-операции, транспортные ошибки, SSE-контракт | `packages/protocol/src/api.ts` (`HttpApi.make("server")` + 33 группы) |
| `schema` | публичные формы и durable-события | `packages/schema/src` |
| `core` | рантайм и персистентность: сессии, инструменты, права, плагины, MCP | `packages/core/src` |
| `server` | HTTP, авторизация, кодирование и доставка событий | `packages/server/src/routes.ts`, `event-feed.ts` |
| клиенты | только состояние и рендер | TUI, desktop, web, phone, ACP, SDK |

**факт** Граница протокола единственная: `packages/protocol/openapi.json` (1 046 790 B) генерируется из `HttpApi`, клиенты —
из него же (`script/generate-openapi.ts`), Rust-клиент — из `ClientApi` (`packages/cli-rs/docs/architecture.md`, «The API client»).
**факт** Один сервер обслуживает много каталогов: группы за `locationMiddleware`, сессии — за `sessionLocationMiddleware` (`api.ts`).
Локация = рабочая папка, поэтому одна служба держит сессии нескольких репозиториев одновременно.
**факт** Почему TUI и десктоп на одном core: десктоп кладёт CLI в бандл вне `app.asar` и сам поднимает службу (`packages/desktop/README.md`);
TUI по умолчанию подключается к той же службе, а не поднимает свою (`packages/cli/src/commands/commands.ts`: `--standalone`, `--server`);
Rust-клиент «shares sessions, the background service, and `cli.json` with the TypeScript client» (`packages/cli-rs/README.md`).

## 2. Петля агента

**факт** Ход — не цикл вокруг инструментов, а шаги поверх durable-истории: приём входа в inbox → доставка → Step → вызовы →
публикация итога → перечитывание истории → следующий Step. «The runner never delegates orchestration to an in-memory tool loop».
**факт** Каждый локальный вызов становится durable **до** побочных эффектов; вызовы стартуют конкурентно, публикация результатов
сериализована; Step публикует ровно одно терминальное событие (`specs/v2/session.md`).
**факт** Ретраи узкие: 1 запрос + до 4 повторов с джиттером; неполный стрим после durable-вывода продолжается синтетической
инструкцией; отказ по контексту даёт ровно одно перестроение (`specs/v2/session.md`, «Retry Is Narrow And Observable»).
**факт** Стриминг — SSE; дельты текста/рассуждений/ввода инструментов живые только, в replay не попадают.
**факт** Один encoded feed на сервер: кодирование один раз, у каждого соединения своя очередь на 4 096 кадров; переполнение
убивает только это соединение (`specs/v2/event-stream-architecture.md`).
**факт** Границы ошибок инструмента: `ToolFailure` (виден модели) / interruption (отмена) / defect (отказ); ловить `catchCause`
вокруг `execute` запрещено — съедает отмену (`specs/v2/tools.md`).
**факт** Падение процесса восстанавливается по write-ahead claim: на старте claimed-сессии продолжаются, висящие вызовы помечаются
failed; «не гарантирует exactly-once» (`specs/v2/session.md`, «Recovery Boundaries Stay Explicit»).

## 3. Инструменты и разрешения

**факт** Встроенные инструменты — это плагины (`packages/core/src/tool/plugin/`): read, write, edit, patch, shell, grep, glob,
webfetch, websearch, todo, skill, question, session-search, subagent, mcp, codemode-agents. Один `Tool.make` даёт три значения:
`output` (машинное, для Code Mode), `content` (модели, durable), `metadata` (UI) (`specs/v2/tools.md`).
**факт** Code Mode: `execute` исполняет JavaScript в песочнице без ФС, импортов и таймеров, с `fetch` и каталогом инструментов;
включён по умолчанию (`codemode: true`), отключение возвращает инструменты прямым списком в каждом запросе (`packages/core/src/tool/AGENTS.md`).
**факт** Права — упорядоченные правила `{action, resource, effect}` в `opencode.jsonc`, побеждает последнее совпадение; слои
`defaults → agent → session` (override), сохранённые одобрения — fallback, не перебивающий `deny`/`allow`; композиция — решётка
`deny > ask > allow`; пути на macOS/Windows без учёта регистра (`packages/core/src/permission/policy.ts`).
**факт** Действия: `shell`, `edit`, `read`, `webfetch`, `websearch`, `external_directory`, `skill`, `subagent`, имя MCP-инструмента.
**факт** Два встроенных агента: `build` (полный доступ) и `plan` (запрет правок, bash спрашивает), переключение по Tab (`README.md`).
**факт** Отказ не глотается листом: `Permission.BlockedError` всплывает и превращается в ошибку модели с причиной политики.

## 4. Контекст и память

**факт** Компакция: `auto: true`, `keep.tokens: 15000`, `buffer: "15%"` (≥16k) от окна модели, `background: true` — сводка
пишется заранее; сводка структурная, полный транскрипт остаётся durable, native-состояние провайдера через границу не идёт
(https://opencode.ai/docs/compaction/; `specs/v2/session.md`). Переполнение до durable-вывода — одна аварийная компакция и повтор
того же Step; второе переполнение терминально.
**факт** Инструкции — дельты значений: контент-адресуемые блобы, ключ → SHA-256, эпоха сбрасывается на границе компакции
(`specs/v2/session.md`). Кэш префикса защищён явно: на финальном Step определения инструментов остаются с `toolChoice: "none"`,
«so the cached prompt prefix survives» (`specs/v2/tools.md`). Память между сессиями — SQLite + `.opencode/` и `AGENTS.md`.

## 5. Сессии и состояние

**факт** Состояние — SQLite-файл `opencode.db` в каталоге данных (`packages/cli/src/database-path.ts`). Endpoint'а «история сессии»
нет: replay идёт по durable-логу `sessions.log({sessionID, after, follow})` с курсором и маркером синхронизации.
**факт** Операции: fork (копия сообщений до границы), revert, move между локациями, archive/unarchive, export/import файлом
(`packages/cli/src/index.ts`). Шаринга ссылкой в протоколе v2 нет: группы `share` не существует; удалённый доступ — `pair`/OpenTunnel.
**факт** Параллельность: разные сессии идут конкурентно, повторы wake той же схлопываются в один дренаж; прерывание
останавливает только локально принадлежащее выполнение и не удаляет вход (`SessionRunCoordinator`).
**факт** Клиент состояния не хранит: Rust-клиент держит копию состояния сервера, кормит её потоком событий, виды обновляются
по ревизиям (`packages/cli-rs/docs/architecture.md`, «The store»).

## 6. Субагенты

**факт** `subagent` порождает **дочернюю сессию**, а не поток: возвращает `sessionID` сразу, ребёнок работает в фоне, по простою
родителю приходит `<background-result kind="subagent">`; продолжение — тем же вызовом с `sessionID` (в т.ч. в запущенного ребёнка).
**факт** Контекст ребёнка свежий; описание инструмента требует передать весь контекст и запрещает «sleep, poll, proactively check»
(`packages/core/src/tool/plugin/subagent.ts`). Предел вложенности — `experimental.subagent_depth`, по умолчанию 1; `mode: primary`
не может быть субагентом; доступ — право `subagent` с id агента. Падение ребёнка восстанавливает владеющий Job.

## 7. Расширяемость

**факт** Плагины трёх видов: TS-плагины в Bun (`packages/plugin`; живут и на сервере, и в TUI), script-плагины
(`plugin.toml` + `init.js` в урезанном JS-рантайме psychoscript), встроенные плагины-инструменты (`packages/cli-rs/README.md`).
**факт** MCP в обе стороны: сервер потребляет MCP-серверы (`packages/core/src/mcp`, группа `mcp`), а клиент может отдавать
серверу свои MCP-инструменты по websocket (`packages/cli-rs/crates/api/src/client_mcp.rs`).
**факт** Скиллы, команды, темы, keybinds, references, websearch — группы протокола; ACP — редакторы, SDK — встраивание.
**факт** Кастомные провайдеры: каталог models.dev + 40 адаптеров по протоколам (chat/messages/responses/embeddings/images/video)
+ универсальный `openai-compatible` для локальных серверов (`packages/ai/package.json`). Цена видна в Rust-порте: контракт
плагина — отдельный ABI (`docs/plugin-abi.md`), а расхождения с TS фиксируются поштучно (`parity/deviations/`: >100 файлов).

## 8. UI/UX

**факт** TUI — TypeScript/Solid на OpenTUI (`@opentui/core 0.9.13`): `.go` в репозитории нет ни одного файла. Rust-клиент берёт
те же крейты OpenTUI 0.9.13 (`packages/cli-rs/Cargo.toml`) — один движок рендера на два языка.
**факт** Экран: маршруты `Home | Session{id} | Plugin{id}`, табы, rail, toasts, DevTools, оверлеи плагинов и диалоги поверх;
контент — markdown, код с подсветкой tree-sitter, диффы, mermaid, latex; `mini` — режим в скроллбеке (`docs/architecture.md`).
**факт** Десктоп — Electron + Solid; дисциплина состояний (один union, чистая `transition`, драйвер на краю), i18n меню,
SQLite вместо файлов (`packages/desktop/AGENTS.md`). Мобильный клиент штатный: push `permission|form|turn|plugin`,
решения `once|always|reject`, шифрованный конверт через relay (`specs/v2/push.md`).

## 9. Что забрать (мнение, с ценой переноса)

1. **HTTP+SSE как единственная граница core↔клиенты.** Цена: разные единицы поставки, авторизация (у них пароль на службу),
   версионирование протокола; выигрыш — фронты не делят память с ядром и не тянут его зависимости.
2. **Protocol-first + генерация клиентов** (`HttpApi` → OpenAPI → клиенты). Цена: кодоген и запрет править клиент руками;
   выигрыш — Rust-клиент получает типы из того же источника, что TS.
3. **Клиентский store с ревизиями и `changes_since`.** Мутация пишет `Changes`, хранятся 256 ревизий, вид просит дельту.
   Цена: один модуль на клиент; выигрыш — сколько угодно видов обновляются независимо с ограниченной памятью.
4. **Права как данные:** правила, last-match, решётка `deny>ask>allow`, слои defaults→agent→session. Цена: движок матчинга
   и формат в конфиге; выигрыш — политику можно объяснить и протестировать без UI.
5. **Компакция `auto`/`keep.tokens`/`buffer %` + фоновая сводка.** Цена: фоновый вызов модели и блоб сводки;
   выигрыш — предсказуемый порог вместо «упало по контексту».
6. **Субагент = дочерняя сессия:** фон, `background-result`, лимит глубины, продолжение по `sessionID`. Цена: дочерние сессии
   в той же БД и результат синтетическим входом; выигрыш — параллелизм без отдельного оркестратора.
7. **Durable inbox + write-ahead claim.** Вход идемпотентен по id, выполнение переживает падение, висящие вызовы — failed.
   Цена: +1 таблица и правило восстановления; выигрыш — не теряем ход при Ctrl-C и рестарте.

## 10. Что не забирать (мнение, с причиной)

- **Bun/Node/Electron в базовом контуре:** 225 МиБ распакованного пакета и JIT-рантайм против «≤50 МБ, старт ≤1 с».
- **Effect/Schema как обязательный слой:** язык в языке (сервисы, слои, fibers); на Rust переносится идея границ, не механика.
- **Code Mode на JavaScript:** в Rust это второй рантайм; на стадии 1 хватает прямых вызовов инструментов.
- **Плагины с рендером в TUI:** ABI + сотня расхождений (`parity/deviations/`) — отдельный продукт внутри продукта.
- **40 рукописных адаптеров провайдеров:** хватает `openai-compatible` + 2–3 нативных; каталог моделей — данные, а не код.
- **Сервисы voice/video/spaces/machines/tunnel на старте:** каждый тянет группу протокола и тесты; в v2 уже 33 группы.

## 11. Источники

Файлы (ветка `dev`, 2026-12-06): `package.json`, `README.md`, `specs/v2/{README,session,tools,event-stream-architecture,push}.md`,
`packages/protocol/src/api.ts`, `packages/cli/src/{index.ts,database-path.ts}`, `packages/cli/src/commands/commands.ts`,
`packages/core/src/permission/policy.ts`, `packages/core/src/tool/{AGENTS.md,plugin/subagent.ts}`,
`packages/desktop/{README,AGENTS}.md`, `packages/cli-rs/{README.md,docs/architecture.md,docs/plugin-abi.md,Cargo.toml}`.
Документация и метаданные: https://opencode.ai/docs/{providers,permissions,tools,compaction}/ · https://github.com/anomalyco/opencode · https://registry.npmjs.org/@opencode/cli-darwin-arm64/latest · https://models.dev/
