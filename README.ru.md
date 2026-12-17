# Сборка Pitergram для Windows x64

[Описание и первый запуск](README.md) · [История изменений](CHANGELOG.md)

Нужны Rust stable с MSVC, Visual Studio Build Tools с C++, Windows SDK, Python 3.11+ и NSIS 3 (`makensis` в PATH). Внутренние имена пакетов оставлены от Oxigram, чтобы проще было переносить исправления из исходного проекта.

В PowerShell из корня репозитория:

```powershell
cargo test --locked --no-default-features -p oxigram-core -p oxigram-native
cargo build --locked --release --no-default-features -p oxigram-native
Invoke-WebRequest https://github.com/pytgcalls/ntgcalls/releases/download/v3.0.7/ntgcalls.windows-x86_64-shared_libs.zip -OutFile target/ntg.zip
python packaging/windows.py target/release/oxigram-native.exe target/ntg.zip
```

В `target/pitergram` появятся установщик, переносной архив и `SHA256SUMS.txt`. Скрипт сверяет SHA-256 архива NTgCalls до распаковки. Персональные ключи Telegram для сборки не нужны.

## Выпуск обновлений

Включите GitHub Actions для форка. Обновите версии обоих пакетов в `core/Cargo.toml`, `native/Cargo.toml` и `Cargo.lock`, затем `CHANGELOG.md`. Отправьте тег `vX.Y.Z`, соответствующий версии приложения. Задача **Pitergram Windows x64** запустит тесты и опубликует сборку в Releases. Её также можно запустить вручную из вкладки Actions для ещё не опубликованной версии.
