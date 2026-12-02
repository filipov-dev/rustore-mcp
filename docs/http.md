# HTTP-режим и Docker

Обычно MCP-клиент сам запускает `rustore-mcp serve` на машине агента и говорит с ним через stdio. HTTP-режим (`serve --http-config <файл>`) нужен, когда у клиента нет локального бинарника (облачный агент, клиент только с удалёнными MCP-серверами) или когда один сервер с одним ключом RuStore API компании обслуживает нескольких агентов.

Ключ RuStore API при этом остаётся на стороне сервера и по сети не ходит. Клиенты приходят со своими токенами доступа к MCP; у каждого токена свой уровень доступа и наборы инструментов. Инструменты, уровни доступа, наборы ([MCP-инструменты](tools.md)) и вырезание учётных данных из ответов ([Безопасность](security.md)) — те же, что у stdio-сервера.

## Как это устроено

- `POST /mcp` — Streamable HTTP без сессий: каждый запрос обрабатывается отдельно, ответы — `application/json`. Другие методы отвечают `405`. `GET /health` — проверка готовности без токена: `{"status":"ok","service":"rustore-mcp",…}`.
- Все настройки — в одном [файле TOML](#файл-настроек), он читается при запуске. Неизвестное поле — ошибка запуска. После изменений перезапустите сервер.
- Адрес по умолчанию — `127.0.0.1:8766` (`listen`), то есть только локальные подключения.
- Ключ RuStore API — из профиля (`profile`) в системном хранилище машины сервера, как у stdio-сервера. В контейнере или сервисе, где системного хранилища нет, — из файла секрета `key_file` (только Unix, [права](#права-файла-секрета)): JSON `{"keyId", "privateKey"}` или только приватный ключ вместе с `key_id`. Токен RuStore API сервер получает по ключу сам и держит только в памяти; один токен используют все клиенты.
- Проект и сервисный токен push (набор `push`) — из того же профиля (`auth push login`) или из файла секрета `push_file` с теми же правами: JSON `{"projectId", "serviceToken"}`. С `key_file` системное хранилище не читается, и push настраивается только через `push_file`.
- Клиент присылает `Authorization: Bearer <токен доступа>`. Сервер знает только SHA-256 токенов (`[[tokens]]`) и сравнивает их за постоянное время: без токена, с чужим или коротким токеном — `401`. Заголовок `Authorization` в MCP дальше не передаётся.
- Уровень доступа сервера (`access`) — потолок для токенов: токен с уровнем выше — ошибка запуска. `toolsets` — наборы для токенов, у которых своих наборов нет.
- Динамических наборов в HTTP-режиме нет. Пользовательские инструменты — только из `tools_file`: `tools.toml` пользователя не читается.
- Инструменты с локальными файлами (загрузка сборок, иконки и скриншотов, выгрузка отзывов, `upload_build`, `reviews_export`, `listing_export`, `listing_apply`, `sync_screenshots`) не регистрируются, а `save_to` у `payments_report` и `catalog_summary` недоступен: у сервера нет доступа к файлам машины агента.

## Файл настроек

Полный пример. Обязателен только раздел `[[tokens]]`. Пример для Docker — `http.example.toml` в корне репозитория.

```toml
# http.toml
listen = "127.0.0.1:8766"
allowed_hosts = ["mcp.example.com"]
allowed_origins = ["http://localhost:6274"]
max_request_bytes = 1048576

profile = "shared"
# Вместо ключа и учётных данных push из профиля:
# key_file = "/run/secrets/rustore-key"
# key_id = "<keyId>"
# push_file = "/run/secrets/rustore-push"

access = "write"
toolsets = ["apps", "releases", "reviews"]
tools_file = ["/etc/rustore-mcp/tools.toml"]
timeout = 60
max_response_bytes = 262144
log_level = "info"

[[tokens]]
name = "ci"
sha256 = "<64 hex-символа>"

[[tokens]]
name = "release-bot"
sha256 = "<64 hex-символа>"
access = "write"
toolsets = ["apps", "releases", "listing"]
```

| Поле | Что задаёт | По умолчанию |
| --- | --- | --- |
| `listen` | Адрес `<IP>:<порт>`. | `127.0.0.1:8766` |
| `allowed_hosts` | Дополнительные допустимые значения `Host`: имя (с любым портом) или `имя:порт`. | нет |
| `allowed_origins` | Допустимые `Origin` браузерных клиентов, например `http://localhost:6274` (`:*` — любой порт). | нет |
| `max_request_bytes` | Предел тела запроса, байты; больше — `413`. | `1048576` (1 МиБ) |
| `profile` | Профиль с ключом и учётными данными push. Из него же берутся имена пакетов, в том числе с `key_file`, если такой профиль есть. | `default` |
| `key_file` | Ключ RuStore API из файла секрета ([права](#права-файла-секрета), только Unix) вместо ключа профиля. | нет |
| `key_id` | keyId, если в `key_file` только приватный ключ. Без `key_file` — ошибка запуска. | нет |
| `push_file` | Проект и сервисный токен push из файла секрета ([права](#права-файла-секрета), только Unix) вместо учётных данных профиля. С `key_file` push настраивается только так. | нет |
| `access` | Уровень доступа сервера и потолок для токенов: `read`, `write` или `destructive`. | `read` |
| `toolsets` | Наборы токенов без своих наборов или `["all"]`. | `apps`, `releases`, `reviews` |
| `tools_file` | Файлы [пользовательских инструментов](tools.md#пользовательские-инструменты). | нет |
| `timeout` | Таймаут одного запроса к API, секунды. | `60` |
| `max_response_bytes` | Предел ответа API для агента, байты. | `262144` (256 КиБ) |
| `log_level` | Уровень или фильтр логов в stderr. | `RUST_LOG`, иначе `warn` |
| `[[tokens]]` | [Токены доступа](#токены-доступа), хотя бы один. | обязательно |

Относительные пути считаются от рабочего каталога сервера. Поля `allow_path` нет: с ним сервер не запустится, потому что локальные файлы в HTTP-режиме выключены. Остальные настройки профиля (наборы, файлы инструментов, таймаут, пределы, логи) в HTTP-режиме не действуют, но его права остаются границей, как описано ниже.

### Права

Файл настроек может изменить и агент. Поэтому если сервер берёт из профиля хоть какие-то учётные данные (ключ RuStore API или push), файл не даёт больше прав, чем есть у профиля:

- уровень `access` нужно задать **и в файле, и в профиле** ([`rustore-mcp ui`](cli.md#ui)). Если в файле он выше, чем в профиле, сервер не запустится;
- на macOS права профиля ещё и одобрены владельцем. Неодобренные права не действуют: сервер работает с одобренными, уровни токенов понижаются вместе с ними, в stderr выводится предупреждение.

| Учётные данные | Кто задаёт права |
| --- | --- |
| Ключ из профиля, push из профиля или не настроен | файл в пределах прав профиля |
| Ключ из профиля, push из `push_file` | файл в пределах прав профиля |
| Ключ из `key_file`, с `push_file` или без него | только файл |

С `key_file` системное хранилище не читается, из профиля берутся только имена пакетов. Защитите файл настроек от изменений: сделайте его владельцем другого пользователя или монтируйте только на чтение.

### Права файла секрета

Файл `key_file` или `push_file` может быть ссылкой (так монтирует секреты Kubernetes): сервер проверяет файл, на который она ведёт. Подходит один из вариантов:

- права `0600` или `0400`: доступ есть только у владельца;
- в Linux — файл, который ACL открывает только пользователю сервера. Владелец файла — root или этот же пользователь, а у группы, других пользователей и остальных доступа нет.

Второй вариант — это `LoadCredential=` в systemd 254 и новее с ядром Linux 6.3 и новее: файл принадлежит root, его права — `0400`, а пользователю сервиса чтение открывает ACL. Из-за маски ACL такие права выглядят как `0440`. В более старых системах файл принадлежит пользователю сервиса, и права остаются `0400`.

Файл `0440` без такого ACL — ошибка запуска. Если ACL не прочитать или он записан неверно, файл тоже не принимается.

## Токены доступа

Токен доступа — случайная строка из 32–512 символов, которую оператор сервера выдаёт клиенту. Это не ключ и не токен RuStore API: токен только пускает к серверу. Создайте токен и его хеш:

```bash
TOKEN="$(openssl rand -hex 32)"
printf '%s' "$TOKEN" | sha256sum      # macOS: shasum -a 256
```

Токен отдайте клиенту (в конфигурацию его MCP-клиента), в файл настроек запишите только хеш:

```toml
[[tokens]]
name = "ci"
sha256 = "<64 hex-символа>"
```

| Поле токена | Что задаёт | По умолчанию |
| --- | --- | --- |
| `name` | Имя в логах сервера: `A-Z`, `a-z`, `0-9`, `.`, `_`, `-`, до 64 символов. | обязательно |
| `sha256` | SHA-256 токена, 64 шестнадцатеричных символа. | обязательно |
| `access` | Уровень доступа, не выше `access` сервера. | `read` |
| `toolsets` | Наборы токена или `["all"]`. Пустой список — ошибка. | наборы сервера |

Имена и хеши не должны повторяться; неизвестные поля, неизвестные наборы и уровни — ошибка запуска. Чтобы отозвать токен, удалите его запись и перезапустите сервер.

## Запуск на машине

```bash
rustore-mcp auth login --profile shared --key-file ~/Downloads/rustore-key.json
rustore-mcp serve --http-config ~/rustore/http.toml   # profile = "shared"
# rustore-mcp: MCP endpoint http://127.0.0.1:8766/mcp
```

Профиль задаёт поле `profile` файла, с `--profile` сервер не запустится. Если нужны права сверх чтения, сначала дайте их профилю в `rustore-mcp ui` ([Права](#права)).

`Host` запроса должен быть loopback-именем (`localhost`, `127.0.0.1`, `::1` с любым портом), адресом `listen` или именем из `allowed_hosts`, иначе `403` ещё до проверки токена (защита от DNS rebinding). Запросы из браузера с заголовком `Origin` отклоняются, пока `Origin` не разрешён в `allowed_origins`. Сервер завершается по SIGINT и SIGTERM.

Вне loopback ставьте сервер за reverse proxy с TLS (nginx, Caddy, Traefik) или в закрытую сеть и добавьте имя прокси в `allowed_hosts`: сервер говорит по обычному HTTP, а токены доступа идут в заголовках.

### systemd

Файл `/etc/systemd/system/rustore-mcp.service` для бинарника `/usr/local/bin/rustore-mcp`; ключ — файл секрета из `LoadCredential=`, доступный только пользователю сервиса ([права](#права-файла-секрета)). Переменные в файле настроек не раскрываются, поэтому в `/etc/rustore-mcp/http.toml` укажите полный путь: `key_file = "/run/credentials/rustore-mcp.service/rustore-key"`. Пользователь сервиса должен читать `http.toml` (например, права `0644`), но не должен его менять:

```ini
[Unit]
Description=RuStore MCP server (HTTP)
After=network-online.target
Wants=network-online.target

[Service]
LoadCredential=rustore-key:/etc/rustore-mcp/rustore-key.json
ExecStart=/usr/local/bin/rustore-mcp serve --http-config /etc/rustore-mcp/http.toml
DynamicUser=yes
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now rustore-mcp
curl http://127.0.0.1:8766/health
```

### За reverse proxy с TLS

Пример для nginx:

```nginx
server {
    listen 443 ssl;
    server_name mcp.example.com;
    # ssl_certificate и ssl_certificate_key — ваши сертификаты

    location /mcp {
        proxy_pass http://127.0.0.1:8766;
        proxy_set_header Host $host;
        proxy_http_version 1.1;
        proxy_buffering off;
        proxy_read_timeout 120s;
    }
}
```

В файле настроек нужен `allowed_hosts = ["mcp.example.com"]`. Proxy не должен логировать заголовок `Authorization`.

## Docker

В репозитории есть `Dockerfile` (статический бинарник musl в минимальном образе Alpine, из пакетов только корневые сертификаты для TLS RuStore API, пользователь `10001`, порт `8766`, `HEALTHCHECK` по `/health`) и примеры `compose.yaml` и `http.example.toml`.

```bash
mkdir -p secrets
cp ~/Downloads/rustore-key.json secrets/rustore-key.json
sudo chown 10001 secrets/rustore-key.json   # владелец — пользователь контейнера
chmod 600 secrets/rustore-key.json
cp http.example.toml http.toml              # впишите в него SHA-256 своего токена
docker compose up --build -d
docker compose logs -f rustore-mcp
curl http://127.0.0.1:8766/health
```

- Ключ монтируется секретом `/run/secrets/rustore-key` и в образ не попадает (`secrets/`, `http.toml` и файлы ключей исключены `.dockerignore` и `.gitignore`). Файл секрета Docker Compose монтирует с правами и владельцем файла хоста, поэтому владельцем должен быть uid `10001` (или запускайте контейнер с `user:` владельца файла). Ключ с правами для группы или остальных сервер не принимает.
- `http.toml` монтируется только на чтение в `/etc/rustore-mcp/http.toml`. Его должен читать uid `10001` (например, права `0644`): ключей и самих токенов в нём нет. В образе файла настроек нет, без него контейнер не запустится.
- В контейнере нужен `listen = "0.0.0.0:8766"`, как в примере: иначе опубликованный порт не ответит.
- Порт публикуется только на loopback хоста (`127.0.0.1:8766`). `allowed_hosts = ["rustore-mcp"]` в примере разрешает обращения других контейнеров той же сети по имени сервиса.
- Уровень доступа, наборы и другие настройки меняйте в `http.toml`, затем перезапустите контейнер (`docker compose restart`). Для набора `push` добавьте второй секрет и укажите его путь в `push_file`. Контейнер работает с `read_only`, без capabilities и с `no-new-privileges`.

Без Compose:

```bash
docker build -t rustore-mcp .
docker run --rm -p 127.0.0.1:8766:8766 \
  -v "$PWD/http.toml:/etc/rustore-mcp/http.toml:ro" \
  -v "$PWD/secrets/rustore-key.json:/run/secrets/rustore-key:ro" \
  rustore-mcp
```

## Подключение клиента

Клиенту нужны адрес `/mcp` (а не `/health`) и токен доступа в заголовке `Authorization`. Claude Code:

```bash
claude mcp add --transport http --scope user rustore http://127.0.0.1:8766/mcp \
  --header "Authorization: Bearer $TOKEN"
```

Токен сохраняется в конфигурации Claude Code (для `--scope project` — в `.mcp.json` проекта, не коммитьте его). Проверка: `claude mcp list` или `/mcp` в сессии.

Codex (`~/.codex/config.toml`), токен — из переменной окружения, в которой запускается Codex (сам `rustore-mcp` её не читает):

```toml
[mcp_servers.rustore]
url = "http://127.0.0.1:8766/mcp"
bearer_token_env_var = "RUSTORE_MCP_TOKEN"
```

Клиенты с форматом `mcpServers`:

```json
{
  "mcpServers": {
    "rustore": {
      "type": "http",
      "url": "http://127.0.0.1:8766/mcp",
      "headers": { "Authorization": "Bearer <токен доступа>" }
    }
  }
}
```

`connect` к HTTP-режиму не относится: он работает с локальным бинарником и системным хранилищем машины агента.

## Проверка

```bash
curl http://127.0.0.1:8766/health
curl -s http://127.0.0.1:8766/mcp \
  -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
  -H "Authorization: Bearer $TOKEN" \
  --data '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

| Ответ | Причина |
| --- | --- |
| `401` с `WWW-Authenticate: Bearer` | Нет `Authorization: Bearer …`, заголовок повторён или в другом формате, токен короче 32 символов или его хеша нет в `[[tokens]]` (`error="invalid_token"`). |
| `403` | `Host` не разрешён (`allowed_hosts`) или браузерный `Origin` не разрешён (`allowed_origins`). |
| `413` | Тело больше `max_request_bytes`. |
| Инструмент вернул ошибку `HTTP 401` или ошибку получения токена от RuStore | RuStore не принял ключ сервера: ключ удалён или отключён в консоли RuStore. Замените ключ на сервере. |
| Инструмент вернул ошибку `HTTP 403` от RuStore | У ключа сервера не отмечен метод API или приложение: исправьте ключ в консоли RuStore («Компания → RuStore API»). |

## Переход с флагов

Раньше HTTP-режим запускался как `serve --http …`, и все настройки передавались флагами. С этими флагами сервер теперь не запускается и называет `--http-config`. Перенесите их в файл:

| Флаг | Поле файла |
| --- | --- |
| `--http` | `serve --http-config <файл>` |
| `--listen` | `listen` |
| `--profile` | `profile` |
| `--key-file`, `--key-id`, `--push-file` | `key_file`, `key_id`, `push_file` |
| `--access-tokens <файл>` | записи `[[tokens]]` из этого файла, без изменений |
| `--allowed-host`, `--allowed-origin` | `allowed_hosts`, `allowed_origins` (списки) |
| `--max-request-bytes` | `max_request_bytes` |
| `--allow-write` | `access = "write"` |
| `--allow-destructive` | `access = "destructive"` |
| `--toolsets`, `--tools-file` | `toolsets`, `tools_file` (списки) |
| `--timeout`, `--max-response-bytes`, `--log-level` | `timeout`, `max_response_bytes`, `log_level` |

Раньше права профиля в HTTP-режиме не учитывались. Теперь, если из профиля берётся ключ или учётные данные push, права файла ограничены правами профиля, на macOS — одобренными. Задайте их в `rustore-mcp ui`. С `key_file` учётные данные профиля не читаются, и права задаёт только файл ([Права](#права)).
