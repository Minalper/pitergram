# Сборка Pitergram для Windows x64 и macOS Universal

[Описание и первый запуск](README.md) · [История изменений](CHANGELOG.md)

Команды выполняются из корня репозитория. Внутренние имена пакетов остались от Oxigram. Ключи Telegram для сборки и тестов не нужны. Как и в GitHub Actions, собираем с `--no-default-features` и явно включаем `oxigram-native/plugins`.

## Windows x64

Нужны Rust stable с MSVC, Visual Studio Build Tools с C++, Windows SDK, Python 3.11+ и NSIS 3 (`makensis` в PATH).

В PowerShell из корня репозитория:

```powershell
cargo test --release --locked --no-default-features --features oxigram-native/plugins -p oxigram-core -p oxigram-native -- --test-threads=1
cargo build --release --locked --no-default-features --features oxigram-native/plugins -p oxigram-native
Invoke-WebRequest https://github.com/pytgcalls/ntgcalls/releases/download/v3.0.7/ntgcalls.windows-x86_64-shared_libs.zip -OutFile target/ntg.zip
python packaging/windows.py target/release/oxigram-native.exe target/ntg.zip
```

В `target/pitergram` появятся установщик, переносной ZIP и `SHA256SUMS.txt`. Скрипт сверяет SHA-256 архива NTgCalls до распаковки.

## macOS 12 и новее: Apple Silicon и Intel

Нужны Rust stable через rustup и инструменты командной строки Xcode. Тесты идут на архитектуре текущего Mac, в приложение попадают обе. Для локальной упаковки задайте имя тега по версии из `Info.plist`: скрипт сверяет её с `native/Cargo.toml`, но не создаёт тег и ничего не публикует.

```bash
export MACOSX_DEPLOYMENT_TARGET=12.0
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo test --locked --release --no-default-features --features oxigram-native/plugins -p oxigram-core -p oxigram-native --target "$(rustc -vV | awk '/^host:/ {print $2}')" -- --test-threads=1
cargo build --locked --release --no-default-features --features oxigram-native/plugins -p oxigram-native --target aarch64-apple-darwin --target x86_64-apple-darwin
export GITHUB_REF_NAME="v$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' packaging/Info.plist)"
bash packaging/macos.sh
```

Скрипт объединяет сборки через `lipo`, проверяет подпись ad hoc и запускает приложение с подключённого образа. DMG и `SHA256SUMS.txt` лежат в `target/mac-dist`. Библиотека NTgCalls в образе — только для arm64; проверка её интерфейса не заменяет тест реального звонка.

## Плагин редактора

Чтобы проверить [пример](native/plugins/uppercase.wat), выполните `wat2wasm native/plugins/uppercase.wat -o uppercase.wasm` (нужен WABT). Перед запуском приложения из того же терминала задайте абсолютный путь:

- PowerShell: `$env:PITERGRAM_COMPOSER_WASM = (Resolve-Path ./uppercase.wasm).Path`
- macOS: `export PITERGRAM_COMPOSER_WASM="$PWD/uppercase.wasm"`

Выделите латинский текст в поле сообщения и нажмите **fx**. Пример меняет регистр выделения, но не отправляет сообщение. Без переменной плагин не подключается.

## Выпуск обновлений

Включите GitHub Actions в форке. Согласуйте версии в `core/Cargo.toml`, `native/Cargo.toml`, `Cargo.lock` и `packaging/Info.plist` (`CFBundleShortVersionString` и номер сборки `CFBundleVersion`). Обновите `CHANGELOG.md`.

- **Стабильный выпуск:** отправьте тег `vX.Y.Z` с версией приложения. [release.yml](.github/workflows/release.yml) запускает тесты и сборки Windows и macOS, проверяет обновление установленной Windows-версии и контрольные суммы обеих сборок. Только после успеха обеих задач публикуется один релиз: EXE, ZIP, DMG и общий `SHA256SUMS.txt`.
- **Предварительная версия только для Mac:** тег `macos-X.Y.Z-beta.N` запускает [macos.yml](.github/workflows/macos.yml). Образ и его контрольные суммы публикуются как отдельный предрелиз без отметки Latest.

Ручного запуска публикации нет. Отдельная [проверка NTgCalls на Apple Silicon](.github/workflows/macos-calls.yml) ничего не публикует.
