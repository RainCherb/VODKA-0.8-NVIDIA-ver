# Как выпускать VODKA 0.8 - NVIDIA ver.

**Канал обновлений:** [RainCherb/VODKA-0.8-NVIDIA-ver](https://github.com/RainCherb/VODKA-0.8-NVIDIA-ver/releases). Это самостоятельная сборка на основе [VODKA от skuza](https://github.com/skuza-oss/vodka) и `larp`, а не официальный релиз исходного проекта. Зеркал для обновления лаунчера и ядра нет. Сборку и публикацию выполняет владелец вручную. Файлы в `docs/upstream-ci/` не запускаются.

**Переход с v0.8.1, v0.8.2 или v0.8.3.** Закройте игру, откройте меню версии в лаунчере, выполните проверку обновлений и подтвердите установку. Для Frame Warp включите переключатель в «Настройки → Апскейлинг и кадры» и установите дополнительный пакет «NVIDIA Reflex 2 Frame Warp 310.7» в «Система → Компоненты». Источник этого пакета не используется для обновления EXE.

**Переход с v0.8.0.** GitHub перенаправляет старый адрес после переименования. Лаунчер v0.8.0 отклоняет такое перенаправление и не может обновить сам себя. Скачайте два файла из [нового канала](https://github.com/RainCherb/VODKA-0.8-NVIDIA-ver/releases/latest), сверьте хеш, распакуйте весь ZIP в отдельную пустую папку. Запустите новый `vodka-launcher.exe`, выберите `vodka.exe` рядом с ним и проверьте пути к игре, данным и кэшу. Старую папку сохраните. Перенос игры, удаление кэша и замена файлов поверх старой установки не нужны. См. также `START-RU.txt` в корне ZIP.

С v0.8.1 обновлятор использует [постоянный ID 1497128153](https://api.github.com/repositories/1497128153). Перед проверкой выпусков, загрузкой истории и установкой он сверяет ID и логин владельца (`175259375`, `RainCherb`), имя и публичный адрес проекта. Перенаправления API запрещены. Для файлов допускается только один переход на разрешённый HTTPS-адрес CDN этого репозитория. При новом переименовании или смене владельца проверка остановится: сначала потребуется выпуск с обновлёнными проверками и ручной переход. Внутренний маркер пары EXE остаётся прежним, это не адрес сетевого запроса.

## 1. Зафиксируйте версию и исходники

Первый выпуск: номер в коде `0.8.0`, тег `v0.8.0`, публичное название **VODKA 0.8 - NVIDIA ver.** Не используйте в теге пробелы, суффикс NVIDIA или сокращение `v0.8`. Если уже опубликованный архив надо исправить, выпустите **новую** версию. Не перезаписывайте старый тег.

Только при подготовке следующего выпуска, например v0.8.5, из корня репозитория:

```powershell
python scripts/bump-nvidia-version.py 0.8.5
git diff
```

Если исходники были получены до переименования, проверьте адреса чтения и отправки командой `git remote -v`. Контроль сборки принимает только действующий адрес `RainCherb/VODKA-0.8-NVIDIA-ver`, не старый псевдоним.

Уточните описание изменений в начале `CHANGELOG.md`, номер в `docs/START-RU.txt` и примеры версий в `tools/benchmark/`. Сверьте номер в `apps/larp/Cargo.toml`, корневом `Cargo.lock`, `launcher/package.json` и файлах `Cargo.toml`, `Cargo.lock`, `tauri.conf.json` в `launcher/src-tauri/`. Зафиксируйте изменения, отправьте их в `main` **своего** репозитория и собирайте именно этот чистый коммит. Не публикуйте пользовательские данные, логи, файлы игры или скачанные отдельно библиотеки.

Для игровой проверки на RTX 3060 используйте [сценарий A/B](https://github.com/RainCherb/VODKA-0.8-NVIDIA-ver/blob/v0.8.4/docs/PERFORMANCE-084-RU.md) из исходников.

## 2. Соберите и проверьте пакет

[Windows MSVC workflow](../.github/workflows/nvidia-windows.yml) собирает артефакт из выбранного коммита на Windows x64 и не публикует релиз. Для выпуска используйте проверенный архив с нужным хешем коммита, а не пакет GNU/MinGW.

Windows x64, PowerShell 7, Git, Rustup, MSVC с C++ x64 и Windows SDK, DXC, Python 3.11+, Node.js 24 и pnpm 11.21.0. Для проверки интерфейса нужен WebView2. Тег сборки берётся из согласованных версий ядра и лаунчера. Для ресурса версии ядра требуется компилятор ресурсов Windows SDK (`rc.exe`), в сборке GNU — `windres`. Переменная `RC` может задавать путь к компилятору для выбранного инструментария.

Для неизменённых шейдеров понадобится локальный исходный архив `vodka-win64.zip` версии `v0.7.5` от skuza. Храните его **вне** репозитория. Утилита проверяет хеш архива, исходники и отпечаток 182 файлов шейдеров. Исполняемые файлы из него не используются. Это входные данные сборки, не источник обновления программы.

```powershell
$ErrorActionPreference = 'Stop'
$tag = python scripts/bump-nvidia-version.py
if ($LASTEXITCODE -ne 0 -or $tag -notmatch '^v[0-9]+[.][0-9]+[.][0-9]+$') { throw 'Проверьте номер версии' }
$repo = 'RainCherb/VODKA-0.8-NVIDIA-ver'
$sourceZip = 'D:\BuildInputs\v0.7.5\vodka-win64.zip'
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
foreach ($name in 'vodka.exe', 'vodka-launcher.exe') {
    $info = (Get-Item -LiteralPath (Join-Path 'dist/vodka-win64' $name)).VersionInfo
    $version = '{0}.{1}.{2}.{3}' -f $info.FileMajorPart, $info.FileMinorPart, $info.FileBuildPart, $info.FilePrivatePart
    if ($version -ne ($tag.Substring(1) + '.0')) { throw "Версия $name не соответствует $tag" }
}
$env:VODKA_SHADER_REPLACE_DIR = Join-Path $PWD 'dist\vodka-win64\shader-replace'
.\scripts\check.ps1 -Scope Runtime
python scripts/check-nvidia-release.py --repo $repo --tag $tag --dist dist
if ($LASTEXITCODE -ne 0) { throw 'Пакет не готов к выпуску' }
```

На любом сбое остановитесь. Для выпуска не используйте `-AllowDirty` или старые EXE. Проверьте запуск лаунчера из распакованного архива в отдельной папке и путь к ядру. Сравните производительность с предыдущей версией на одном сохранении и одинаковых настройках. Успешная сборка и синтетические тесты не доказывают прирост FPS или отсутствие фризов на Windows с реальной RTX.

## 3. Опубликуйте стабильный выпуск

1. Убедитесь, что `$commit` доступен в `RainCherb/VODKA-0.8-NVIDIA-ver`. Создайте новый тег на этом коммите, не на случайно изменившейся вершине ветки. Например, в той же консоли:
   ```powershell
   git tag -a $tag $commit -m "VODKA NVIDIA $tag"
   if ($LASTEXITCODE -ne 0) { throw 'Тег не создан' }
   git push https://github.com/RainCherb/VODKA-0.8-NVIDIA-ver.git "refs/tags/$tag"
   if ($LASTEXITCODE -ne 0) { throw 'Проверьте тег в репозитории' }
   ```
2. [Создайте черновик релиза](https://github.com/RainCherb/VODKA-0.8-NVIDIA-ver/releases/new) и выберите уже созданный тег. Укажите изменения, проверенное оборудование и ограничения тестирования.
3. Прикрепите **два отдельных файла** из `dist`: `vodka-win64.zip` и `SHA256SUMS.txt`. Не загружайте родительскую папку, исходный архив вместо бинарного или файл 7z. Текстовый файл содержит одну строку: SHA-256 финального ZIP в нижнем регистре, два пробела, `vodka-win64.zip`, затем LF. Не переупаковывайте ZIP после проверки.
4. В корне ZIP должны лежать `vodka.exe` и `vodka-launcher.exe` с одинаковым идентификатором сборки и маркером канала `RainCherb/vodka-rtx`, а также папка `shader-replace/`. Проверьте доступность полного исходного кода тега, включая лаунчер, шейдеры и сборочные скрипты. Сохраните [GPL-3.0-or-later](../LICENSE), авторство и уведомления сторонних компонентов. В описании дайте ссылку на исходники именно этого тега.
5. Снимите **This is a pre-release**, выберите **Set as latest release**, затем **Publish release**. Черновик, файлы в ветке или один тег не заменяют публичный стабильный выпуск.

## 4. Проверьте обновление

Откройте [последний выпуск](https://github.com/RainCherb/VODKA-0.8-NVIDIA-ver/releases/latest) без входа в аккаунт. Убедитесь, что тег и оба файла доступны. Загрузите их в отдельную папку, сравните SHA-256 ZIP с локальным оригиналом и проверьте распаковку. SHA-256 выявляет повреждение, но не заменяет цифровую подпись.

Проверяйте переход на следующий релиз из отдельной установки **v0.8.1 или новее**. До подтверждения обновления загрузки архива быть не должно. После перезапуска проверьте номер версии, путь к ядру и целостность через `.\Verify-Portable.ps1`. Если откатитесь на v0.8.0, вернуться на новый канал придётся вручную.

Для отдельной проверки отката можно сохранить оригинальные ZIP и SHA256SUMS.txt релиза v0.8.0 в одной папке. Тест ниже проверяет соответствие содержимого зафиксированному ответу GitHub, парность EXE и состав шейдеров без установки пакета:

```powershell
$env:VODKA_TEST_V080_ZIP = 'D:\BuildInputs\v0.8.0\vodka-win64.zip'
cargo test --manifest-path launcher/src-tauri/Cargo.toml --locked original_archive_matches_the_renamed_release_and_still_unpacks -- --ignored
```
