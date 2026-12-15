# Как выпускать VODKA 0.8 - NVIDIA ver.

**Канал обновлений:** [RainCherb/vodka-rtx](https://github.com/RainCherb/vodka-rtx/releases). Это самостоятельная сборка на основе [VODKA от skuza](https://github.com/skuza-oss/vodka) и `larp`, а не официальный релиз исходного проекта. Зеркал для обновления лаунчера и ядра нет. Сборку и публикацию выполняет владелец вручную. Файлы в `docs/upstream-ci/` не запускаются.

## 1. Зафиксируйте версию и исходники

Первый выпуск: номер в коде `0.8.0`, тег `v0.8.0`, публичное название **VODKA 0.8 - NVIDIA ver.** Не используйте в теге пробелы, суффикс NVIDIA или сокращение `v0.8`. Если уже опубликованный архив надо исправить, выпустите **новую** версию. Не перезаписывайте старый тег.

Для следующего выпуска из корня репозитория:

```powershell
python scripts/bump-nvidia-version.py 0.8.1
git diff
```

Уточните описание изменений в начале `CHANGELOG.md`. Сверьте номер в `apps/larp/Cargo.toml`, корневом `Cargo.lock`, `launcher/package.json` и файлах `Cargo.toml`, `Cargo.lock`, `tauri.conf.json` в `launcher/src-tauri/`. Зафиксируйте изменения, отправьте их в `main` **своего** репозитория и собирайте именно этот чистый коммит. Не публикуйте пользовательские данные, логи, файлы игры или скачанные отдельно библиотеки.

## 2. Соберите и проверьте пакет

Windows x64, PowerShell 7, Git, Rustup, MSVC с C++ x64 и Windows SDK, DXC, Python 3.11+, Node.js 24 и pnpm 11.21.0. Для проверки интерфейса нужен WebView2. В примере первый тег; при следующем выпуске замените его на `v0.8.1`.

Для неизменённых шейдеров понадобится локальный исходный архив `vodka-win64.zip` версии `v0.7.3` от skuza. Храните его **вне** репозитория. Утилита проверяет хеш архива, исходники и отпечаток 182 файлов шейдеров. Исполняемые файлы из него не используются. Это входные данные сборки, не источник обновления программы.

```powershell
$ErrorActionPreference = 'Stop'
$tag = 'v0.8.0'
$repo = 'RainCherb/vodka-rtx'
$sourceZip = 'D:\BuildInputs\v0.7.3\vodka-win64.zip'
$staged = Join-Path $env:TEMP ("vodka-shaders-" + [guid]::NewGuid())
$commit = git rev-parse HEAD
if ($LASTEXITCODE -ne 0) { throw 'Не удалось прочитать коммит' }
$changes = git status --porcelain
if ($LASTEXITCODE -ne 0 -or $changes) { throw 'Проверьте Git и чистоту исходников' }
.\scripts\check.ps1 -Scope Launcher
python .\scripts\stage-upstream-shaders.py $sourceZip $staged
if ($LASTEXITCODE -ne 0) { throw 'Ошибка проверки шейдеров' }
.\scripts\build-release.ps1 -SkipInstaller -ShaderOutputDir $staged -NvidiaPortable
.\dist\vodka-win64\vodka.exe --version
if ($LASTEXITCODE -ne 0) { throw 'Не удалось запустить ядро' }
$env:VODKA_SHADER_REPLACE_DIR = Join-Path $PWD 'dist\vodka-win64\shader-replace'
.\scripts\check.ps1 -Scope Runtime
python scripts/check-nvidia-release.py --repo $repo --tag $tag --dist dist
if ($LASTEXITCODE -ne 0) { throw 'Пакет не готов к выпуску' }
```

На любом сбое остановитесь. Для выпуска не используйте `-AllowDirty` или старые EXE. Проверьте запуск лаунчера из распакованного архива в отдельной папке и путь к ядру. Сравните производительность с предыдущей версией на одном сохранении и одинаковых настройках. Успешная сборка и синтетические тесты не доказывают прирост FPS или отсутствие фризов на Windows с реальной RTX.

## 3. Опубликуйте стабильный выпуск

1. Убедитесь, что `$commit` доступен в `RainCherb/vodka-rtx`. Создайте новый тег на этом коммите, не на случайно изменившейся вершине ветки. Например, в той же консоли:
   ```powershell
   git tag -a $tag $commit -m "VODKA NVIDIA $tag"
   if ($LASTEXITCODE -ne 0) { throw 'Тег не создан' }
   git push https://github.com/RainCherb/vodka-rtx.git "refs/tags/$tag"
   if ($LASTEXITCODE -ne 0) { throw 'Проверьте тег в репозитории' }
   ```
2. [Создайте черновик релиза](https://github.com/RainCherb/vodka-rtx/releases/new) и выберите уже созданный тег. Укажите изменения, проверенное оборудование и ограничения тестирования.
3. Прикрепите **два отдельных файла** из `dist`: `vodka-win64.zip` и `SHA256SUMS.txt`. Не загружайте родительскую папку, исходный архив вместо бинарного или файл 7z. Текстовый файл содержит одну строку: SHA-256 финального ZIP в нижнем регистре, два пробела, `vodka-win64.zip`, затем LF. Не переупаковывайте ZIP после проверки.
4. В корне ZIP должны лежать `vodka.exe` и `vodka-launcher.exe` с одинаковым идентификатором сборки и маркером канала `RainCherb/vodka-rtx`, а также папка `shader-replace/`. Проверьте доступность полного исходного кода тега, включая лаунчер, шейдеры и сборочные скрипты. Сохраните [GPL-3.0-or-later](../LICENSE), авторство и уведомления сторонних компонентов. В описании дайте ссылку на исходники именно этого тега.
5. Снимите **This is a pre-release**, выберите **Set as latest release**, затем **Publish release**. Черновик, файлы в ветке или один тег не заменяют публичный стабильный выпуск.

## 4. Проверьте обновление

Откройте [последний выпуск](https://github.com/RainCherb/vodka-rtx/releases/latest) без входа в аккаунт. Убедитесь, что тег и оба файла доступны. Загрузите их в отдельную папку, сравните SHA-256 ZIP с локальным оригиналом и проверьте распаковку. SHA-256 выявляет повреждение, но не заменяет цифровую подпись.

Старую самостоятельную 0.8.0 или копию из другого лаунчера переводят на этот канал вручную: распакуйте первый NVIDIA-релиз в новую папку, не поверх игры или Americas Launcher. Для проверки `v0.8.1` используйте отдельную установку NVIDIA `v0.8.0`: запросите обновление в лаунчере, проверьте версию и путь после перезапуска. Установка той же версии не проверяет переход.
