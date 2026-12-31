<p align="center"><img src="crates/app/assets/logo/boxfish.svg" width="112" alt="Логотип Boxfish"></p>

<h1 align="center">Boxfish</h1>

<p align="center"><b>SSH-клиент, в котором ИИ-агенты работают на твоих серверах, не получая паролей и&nbsp;ключей</b></p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-555?style=flat-square" alt="Windows">
  <img src="https://img.shields.io/badge/macOS-555?style=flat-square" alt="macOS">
  <img src="https://img.shields.io/badge/Rust-1.100%2B-555?style=flat-square" alt="Rust 1.100+">
</p>

<p align="center"><a href="README.md">English</a> · Русский</p>

<p align="center">
  <a href="#что-умеет">Возможности</a> &nbsp;·&nbsp;
  <a href="#скачать">Установка</a> &nbsp;·&nbsp;
  <a href="#подключить-агента">Подключить&nbsp;агента</a> &nbsp;·&nbsp;
  <a href="docs/guide.md">Инструкция</a>
</p>

<p align="center"><img src="docs/images/agent-request.png" width="100%" alt="Терминал и карточка, в которой агент просит разрешения выполнить команду"></p>

## Агент работает, решаешь ты

Подключи Claude Code, Codex или другую программу с MCP. Агент выполняет команды и работает с файлами через Boxfish и **не получает паролей и ключей, с которыми ты входишь на сервер**. Если для хоста выбрано «спрашивать», **ты видишь точную команду и разрешаешь её или отклоняешь**.

## Что умеет

SSH-клиент для Windows и macOS: терминал, файлы сервера, готовые команды и туннели в одном окне.

### Хосты

Все серверы в одном списке: группы, поиск и пометка боевых серверов. Хосты можно импортировать из `~/.ssh/config`.

<p><img src="docs/images/hosts.png" width="100%" alt="Список хостов с группами и пометкой боевых серверов"></p>

### Агенты под контролем

Доступ задаётся для каждого хоста: нет, спрашивать или сразу. На боевом сервере агент спрашивает перед действиями, даже если для хоста выбрано «сразу», пока ты сам не дашь ему полный доступ на время: 15 минут, 1 час или свой срок, до 24 часов. Забрать доступ можно в любой момент.

Пока он спрашивает, без вопроса с боевого сервера читаются только состояние и список контейнеров. У любого доступного ему хоста агент также без вопроса видит сведения о хосте и сохранённые сниппеты. Действия агентов записываются в журнал.

<p><img src="docs/images/agents.png" width="100%" alt="Страница «Агенты»: доступные хосты и журнал"></p>

### Файлы рядом с терминалом

Дерево файлов сервера, загрузка перетаскиванием, скачивание, встроенный редактор или твой внешний, слежение за логами. Файлы компьютера можно открыть рядом с файлами сервера.

<p><img src="docs/images/files.png" width="100%" alt="Дерево файлов сервера рядом с терминалом"></p>

### Сниппеты

Сохранённые команды: общие или для одного хоста. Клик вставляет команду в терминал, кнопка ▷ выполняет её.

<p><img src="docs/images/snippets.png" width="100%" alt="Сохранённые команды рядом с терминалом"></p>

### Туннели

Порт на твоём компьютере ведёт на сервер. Туннель включается и выключается переключателем.

<p><img src="docs/images/tunnels.png" width="100%" alt="Работающий туннель"></p>

### И ещё

**Терминал**<br>
Вкладки, до четырёх терминалов на одном экране, поиск по выводу, повторное подключение. Вкладки одного хоста идут через одно соединение.

**Docker**<br>
Контейнеры по проектам Compose, их логи, запуск, остановка и перезапуск.

**Ключи**<br>
Хранит свои зашифрованные копии приватных ключей, умеет создать новый и установить его на хост.

**Telegram**<br>
На запрос агента можно ответить с телефона через своего бота.

**Темы и языки**<br>
Шесть встроенных тем и свои. Русский и английский.

## Скачать

Оба файла лежат на [странице релизов](https://github.com/uitlaber/boxfish/releases/latest). Что изменилось, написано в [списке изменений](CHANGELOG.md) (по-английски).

- **Windows:** `Boxfish-Setup-<версия>.exe`. Он не подписан; что напишет SmartScreen и что делать, сказано в [инструкции](docs/guide.md#установка-в-windows).
- **macOS:** `Boxfish-<версия>-macos-arm64.dmg`. Только для процессоров Apple, без подписи сертификатом разработчика и без нотаризации, проверялся только на macOS 26; на Intel не проверялся. Первый запуск macOS заблокирует: разреши его в «Системных настройках» → «Конфиденциальность и безопасность». Подробности в [docs/macos.md](docs/macos.md).

Всем остальным — сборка из исходников.

## Сборка и запуск

### Windows

Понадобятся [Rust](https://rustup.rs) с набором MSVC (проверялось на 1.100) и Visual Studio Build Tools с компонентом «Разработка классических приложений на C++». Проверялось на Windows 11.

```powershell
git clone https://github.com/uitlaber/boxfish.git
cd boxfish
cargo build --release -p boxfish
.\target\release\boxfish.exe
```

<details>
<summary>Один файл и установщик</summary>
<br>

Первая сборка занимает несколько минут. Получится один файл `boxfish.exe`, его можно положить в любую папку. В настройках агента записан путь к этому файлу, поэтому после переноса подключи агента заново.

**Установщик.** Нужен ещё [Inno Setup 6](https://jrsoftware.org/isdl.php) (`winget install --id JRSoftware.InnoSetup -e`):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\windows-installer.ps1
```

Получится `target\Boxfish-Setup-<версия>.exe`, без подписи. Как устанавливать и удалять, написано в [инструкции](docs/guide.md#установка-в-windows).

</details>

### macOS

Понадобятся [Rust](https://rustup.rs) 1.100 или новее и Xcode или его инструменты командной строки (`xcode-select --install`). Проверялось на macOS 26 с процессором Apple.

```bash
git clone https://github.com/uitlaber/boxfish.git
cd boxfish
scripts/macos-app.sh
open target/Boxfish.app
```

<details>
<summary>Что собирает скрипт</summary>
<br>

Скрипт собирает `target/Boxfish.app` со значком и подписью. Программа годится только для того Mac, где собрана. Её можно перенести в «Программы». Подробности и ограничения в [docs/macos.md](docs/macos.md).

</details>

## Подключить агента

В Boxfish открой «Агенты» → «Подключить» и скопируй готовую команду. Для Claude Code и Codex она выглядит так:

```powershell
claude mcp add --scope user boxfish -- "C:\Programs\boxfish.exe" mcp
codex mcp add boxfish -- "C:\Programs\boxfish.exe" mcp
```

На Mac путь другой: `/Applications/Boxfish.app/Contents/MacOS/boxfish`.

Boxfish должен быть запущен, окно может быть спрятано. По умолчанию агенты не видят ни одного хоста, доступ включается в настройках хоста. Подробнее в [инструкции](docs/guide.md#агенты).

## Где хранятся данные

<details>
<summary>Папки и хранение паролей в Windows и macOS</summary>
<br>

| Что | Windows | macOS |
| --- | --- | --- |
| Хосты, сниппеты, туннели, темы, настройки, журнал агентов | `%APPDATA%\Boxfish` | `~/Library/Application Support/Boxfish` |
| Пароли и фразы ключей | Диспетчер учётных данных Windows | Связка ключей |
| Приватные ключи, добавленные в Boxfish, в зашифрованном виде | `%APPDATA%\Boxfish\keys` | `~/Library/Application Support/Boxfish/keys` |
| Ключи известных серверов | `~/.ssh/known_hosts`, общий с OpenSSH | `~/.ssh/known_hosts`, общий с OpenSSH |

`~/.ssh/config` Boxfish только читает.

</details>

## Разработка

<details>
<summary>Тесты, учебный сервер и устройство кода</summary>
<br>

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets
```

Посмотреть на программу без настоящего сервера можно с учебным. Он слушает только `127.0.0.1`, пускает любого пользователя с паролем `secret` и знает команды `logs`, `colors`, `flood 1000`:

```powershell
cargo run -p boxfish --example demo_sshd -- 2222 secret
```

В другом окне запусти Boxfish с отдельной папкой данных, чтобы не трогать свои хосты, и подключись к `demo@127.0.0.1:2222`:

```powershell
$env:BOXFISH_DATA_DIR = "$env:TEMP\boxfish-demo"
cargo run
```

На Mac: `BOXFISH_DATA_DIR="$(mktemp -d)" cargo run`.

| Папка | Что внутри |
| --- | --- |
| `crates/app` | Окно, вкладки, хосты, настройки |
| `crates/core` | SSH, хранение хостов и паролей, темы |
| `crates/terminal` | Терминал |
| `crates/files` | Файлы сервера и редактор |
| `crates/tools` | Сниппеты и туннели |
| `crates/mcp` | MCP-сервер, разрешения и журнал агентов |
| `crates/agents` | Страница «Агенты» и карточка запроса |
| `crates/telegram` | Ответы на запросы агентов из Telegram |
| `crates/lang` | Языки интерфейса |

Тексты в коде русские, перевод лежит в `crates/lang/src/en.json`. Если у текста нет перевода, тест не пройдёт.

</details>

## Состояние

Версия 0.1.0, ранняя. Чего пока нет или что не проверено:

- нет автоматических обновлений; установщик для Windows не подписан;
- `ProxyJump` из `~/.ssh/config` не учитывается: промежуточный сервер выбирается в [настройках хоста](docs/guide.md#первое-подключение);
- под macOS нет подписи Developer ID и нотаризации, на Mac с Intel не проверялось: см. [docs/macos.md](docs/macos.md);
- на масштабе экрана 125 и 150 % внешний вид не проверялся.

## Лицензия

Boxfish распространяется под [лицензией MIT](LICENSE).

Лицензии всего остального, что есть внутри программы, собраны в [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt). Сторонние значки: [Simple Icons](crates/app/assets/NOTICE.md) и [Material Icon Theme](crates/files/assets/LICENSE-material-icon-theme).
