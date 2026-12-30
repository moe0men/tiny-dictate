<p align="center">
  <img src="docs/screenshots/recording.gif" width="840" alt="TinyDictate записывает речь: в оверлее постепенно появляется текст скороговорки">
</p>
<p align="center">
  <sub>Демонстрация интерфейса: текст появляется в оверлее по мере распознавания</sub>
</p>

<h1 align="center">TinyDictate</h1>

<p align="center">
  Локальная диктовка для Windows 10/11 — без облака, аккаунтов и истории.
</p>

<p align="center">
  <img alt="Windows 10/11" src="https://img.shields.io/badge/Windows-10%2F11-0078D4?style=flat-square&logo=windows&logoColor=white">
  <img alt="Rust 1.100+" src="https://img.shields.io/badge/Rust-1.100%2B-000000?style=flat-square&logo=rust&logoColor=white">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-24C8DB?style=flat-square&logo=tauri&logoColor=white">
  <img alt="License Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square">
</p>

<p align="center">
  <a href="https://github.com/moe0men/tiny-dictate/releases/latest">
    <img alt="Скачать для Windows" src="https://img.shields.io/badge/Download-Windows-2ea44f?style=for-the-badge&logo=windows&logoColor=white">
  </a>
</p>

TinyDictate живёт в системном трее. Нажмите горячую клавишу, говорите — и текст
появляется в активном поле и в небольшом оверлее. Распознавание идёт офлайн
через [tinyasr](https://github.com/dkaraush/tinyasr), аудио не сохраняется.

## Возможности

- **Только трей.** ЛКМ по значку — начать или остановить запись, ПКМ — настройки.
  Постоянного окна нет.
- **Русский и английский.** Распознавание стартует сразу, а `tinylid` по ходу
  речи определяет язык и при необходимости пересобирает текст на английском.
- **Текст в активное поле.** UI Automation находит редактируемое поле, черновик
  печатается через `SendInput`. Итог копируется в буфер обмена.
- **Оверлей под себя.** Режимы «Текст», «Индикатор», «Индикатор + текст»,
  прозрачность 0–80 %, любой из четырёх углов, учёт автоскрывающейся панели
  задач.
- **Настройки.** Горячая клавиша, микрофон, таймер тишины 5–10 секунд,
  автозапуск с Windows.
- **Обновления с GitHub.** Встроенная проверка релизов: «Проверить обновление» →
  «Обновиться». Для установленной и портативной версии.
- **Всё нужное внутри.** Модель распознавания, Silero VAD и `tinylid` уже в
  поставке; сеть нужна только для проверки и загрузки обновлений.

## Как выглядит

<p align="center">
  <img src="docs/screenshots/settings-main.png" width="300" alt="Главное меню настроек TinyDictate">
</p>
<p align="center"><sub>Главное меню</sub></p>

<p align="center">
  <img src="docs/screenshots/settings-hotkey.png" width="300" alt="Настройка горячей клавиши">
  &nbsp;&nbsp;
  <img src="docs/screenshots/settings-microphone.png" width="300" alt="Выбор микрофона">
</p>
<p align="center"><sub>Горячая клавиша и микрофон</sub></p>

<p align="center">
  <img src="docs/screenshots/settings-overlay.png" width="300" alt="Вид оверлея и прозрачность стекла">
  &nbsp;&nbsp;
  <img src="docs/screenshots/settings-corner.png" width="300" alt="Угол экрана">
</p>
<p align="center"><sub>Вид оверлея, прозрачность и угол экрана</sub></p>

<p align="center">
  <img src="docs/screenshots/settings-silence.png" width="300" alt="Таймер тишины до остановки">
  &nbsp;&nbsp;
  <img src="docs/screenshots/settings-autostart.png" width="300" alt="Автозапуск с Windows">
</p>
<p align="center"><sub>Тишина до остановки и автозапуск с Windows</sub></p>

### Оверлей

<p align="center">
  <img src="docs/screenshots/overlay-text.png" width="360" alt="Оверлей: режим «Текст»">
  &nbsp;
  <img src="docs/screenshots/overlay-both.png" width="408" alt="Оверлей: режим «Индикатор + текст»">
  &nbsp;
  <img src="docs/screenshots/overlay-indicator.png" width="52" alt="Оверлей: режим «Индикатор»">
</p>
<p align="center"><sub>«Текст», «Индикатор + текст» и «Индикатор»</sub></p>

## Как это работает

TinyDictate написан на Rust и работает в Tauri 2; интерфейс — Vanilla
TypeScript и Vite. Меню настроек и оверлей — два отдельных окна без рамок:
меню открывается по ПКМ на значке в трее и закрывается при потере фокуса,
оверлей показывается только во время записи, не забирает фокус и пропускает
клики.

Звук проходит путь: микрофон (`cpal`) → моно → ресемплинг в 16 кГц (`rubato`)
→ `tinyasr::Session`. Сессия сразу стартует с русской модели, поэтому первые
слова не ждут определения языка. Пока идёт речь, `tinylid` получает накопленный
буфер; при уверенном английском создаётся новая сессия, старый текст стирается
в оверлее и поле, а в новую сессию заново подаётся всё накопленное аудио.

Готовые слова и черновик приходят событиями `Commit`, `Partial`, `Replace`,
`Eou`; `text.rs` собирает из них текст. Если в момент старта выбрано
редактируемое поле, `inject.rs` синхронизирует его с распознаванием: дописывает
новые слова и исправляет изменившийся хвост черновика. Запись останавливается
по повторному нажатию или после таймаута тишины, после чего итоговый текст
копируется в буфер обмена.

## Установка

Готовые сборки лежат в [релизах](https://github.com/moe0men/tiny-dictate/releases).
Нужны Windows 10/11 x64; для портативной версии — установленный
[WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/).

| Файл | Что это |
| --- | --- |
| `TinyDictate_<версия>_x64-setup.exe` | Установщик: ставится для всех пользователей в `Program Files`, запросит права администратора. |
| `TinyDictate_<версия>_portable_x64.zip` | Портативная версия: распакуйте в доступную для записи папку. Настройки и WebView2 будут в `data` рядом с `exe`. |

Установщик и portable-архив не подписаны кодом, поэтому SmartScreen может
предупредить при запуске.

После запуска значок появится в трее (в Windows 11 — возможно, в скрытых
значках). По умолчанию: горячая клавиша `Ctrl + Shift + Space`, тишина
5 секунд, оверлей «Текст» в правом нижнем углу.

Обновления встроены в меню: «Проверить обновление» → «Обновиться». Установленная
версия скачает установщик, портативная — архив и заменит файлы рядом с `exe`,
сохранив `data`. Во время записи установка не запускается.

## Разработка

Нужны Windows 10/11 x64, Rust 1.100+, Node.js 22, MSVC Build Tools и PowerShell.

```powershell
git clone https://github.com/moe0men/tiny-dictate.git
cd tiny-dictate
npm ci
npm run fetch-models
npm run tauri dev
```

Модели не хранятся в git: `npm run fetch-models` скачивает их с закреплённой
ревизии tinyasr и проверяет SHA-256. Релизы собираются только в
[GitHub Actions](https://github.com/moe0men/tiny-dictate/actions): тег `vX.Y.Z`
запускает сборку и публикует установщик и portable ZIP в релиз.

Проверки перед отправкой изменений:

```powershell
npm run build
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --lib
cargo check --release --all-targets
```

Правила разработки, архитектура и известные ограничения — в
[AGENTS.md](AGENTS.md).

<details>
<summary>Офлайн-проверка распознавания без микрофона</summary>

```powershell
cargo run --manifest-path src-tauri/Cargo.toml --example transcribe_wav -- path\to\audio.wav
```

Пример принимает PCM16, 16 кГц, моно, сам определяет русский или английский
язык и печатает потоковые события tinyasr.

</details>

## Ограничения

- Только Windows 10/11 x64; оверлей пока только на основном мониторе.
- Ввод в чужие поля ограничен UI Automation и `SendInput`: игры и защищённые
  приложения могут не принимать текст. Тогда остаются оверлей и буфер обмена.
- Английская фраза может первые секунды идти по-русски, пока `tinylid` не
  уверится в языке; затем текст исправляется.
- Для горячей клавиши нужен модификатор (`Ctrl`, `Alt` или `Win`); доступны
  A–Z, 0–9, F1–F12, Space, Enter и Tab.
- Аудио не сохраняется, истории нет; итоговый текст заменяет содержимое буфера
  обмена.
- Автозапуск хранится в реестре текущего пользователя; после переноса
  portable-папки его нужно включить заново.
- Установщик и portable-архив не подписаны — возможны предупреждения
  SmartScreen.
- Встроенное автообновление проверено не во всех сценариях. Если установка не
  запустилась, скачайте нужный файл со страницы релизов вручную.

## Лицензия

Код TinyDictate распространяется по [Apache License 2.0](LICENSE).

## Благодарности

TinyDictate построен на открытых технологиях. Спасибо авторам и сообществам
этих проектов:

- [tinyasr](https://github.com/dkaraush/tinyasr) — офлайн-распознавание речи и
  модели (`en-ru-uk.tzf`, `tinylid.bin`), Apache-2.0.
- [Silero VAD](https://github.com/snakers4/silero-vad) — определение голосовой
  активности, MIT.
- [YODAS v3](https://huggingface.co/datasets/espnet/yodas3) — датасет, на
  котором в основном обучены модели tinyasr, CC BY 3.0.
- [Tauri](https://tauri.app/) — каркас приложения, Apache-2.0 / MIT.
- [Roboto](https://fonts.google.com/specimen/Roboto) — шрифт, Apache-2.0.
- [Material Symbols](https://fonts.google.com/icons) — иконки, Apache-2.0.
- [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/) —
  веб-движок, поставляемый Microsoft отдельно.

Полные уведомления о сторонних компонентах и лицензиях — в
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). TinyDictate не связан с
перечисленными проектами и не поддерживается ими.

Спасибо всем, кто делает открытый софт.
