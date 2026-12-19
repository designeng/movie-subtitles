# Movie Subtitles

Tauri 2 + Vue 3 + TypeScript приложение: скачивает фильм с YouTube (или любого сайта, поддерживаемого yt-dlp),
находит субтитры (OpenSubtitles.com, SubDL.com), показывает их поверх плеера и позволяет
вручную сдвигать таймлайн субтитров. Есть перевод субтитров (Google Cloud Translation).

## Запуск

```sh
brew install ffmpeg      # нужен для склейки видео- и аудиодорожек
pnpm install
pnpm tauri dev
```

Установить последнюю версию из исходников в `/Applications` (macOS):

```sh
make install-local
```

`yt-dlp` скачивается автоматически при первом использовании: зафиксированная
версия, проверка SHA-256 (см. `src-tauri/src/tools.rs`). Свой бинарник можно
указать через `MOVIE_SUBTITLES_YT_DLP=/path/to/yt-dlp`.

Ключи API (OpenSubtitles, SubDL, Google Translate) и папка для фильмов задаются в Settings.
По умолчанию фильмы сохраняются в `~/Library/Application Support/com.savenok.moviesubtitles/videos`.

## Горячие клавиши

| Клавиша | Действие |
|---|---|
| `G` / `H` | субтитры раньше / позже на 0.1 с (`Shift` — 1 с) |
| `Space` | play / pause |
| `←` / `→` | перемотка ±5 с |
| `T` | оригинал → оба → перевод |
| `F` / `Esc` | полноэкранный режим |
| `−` / `+` | размер субтитров |
| `⌘L` | поиск фильма / вставка ссылки |
| `⌘F` | фильтр строк субтитров |
| `[` / `]` | скрыть / показать библиотеку и панель субтитров |
| `⌘,` | настройки |
| `?` | список горячих клавиш |

В списке строк кнопка ⏱ выравнивает все субтитры по строке, которая звучит сейчас.
Файл `.srt` / `.vtt` можно перетащить в окно — он загрузится для выбранного фильма.

Кнопка ⏱ в шапке панели субтитров («Sync to audio») выравнивает субтитры по звуку: ffmpeg достаёт аудио, WebRTC VAD находит речь, [alass](https://github.com/kaegi/alass) подбирает сдвиги (в том числе разные для разных частей фильма). Язык субтитров не важен.

## Структура

- `src-tauri/src/video/` — провайдеры видео (`VideoProvider`), yt-dlp: YouTube (с поиском) и универсальный провайдер для остальных сайтов
- `src-tauri/src/subtitles/` — провайдеры субтитров (`SubtitleProvider`), парсер SRT/VTT
- `src-tauri/src/movies.rs` — поиск оригинального названия и года фильма по названию на любом языке (Wikidata, без ключа)
- `src-tauri/src/translate.rs` — перевод (`Translator`)
- `src-tauri/src/align.rs` — выравнивание субтитров по звуку (ffmpeg + WebRTC VAD + `alass-core`)
- `src-tauri/src/library.rs` — библиотека фильмов; удаление чистит видео, фрагменты, субтитры и переводы
- Данные: `~/Library/Application Support/com.savenok.moviesubtitles/`

## Лицензия

GPL-3.0 (см. `LICENSE`): проект использует `alass-core`, который распространяется под GPL-3.0.
