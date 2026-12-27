# Reading the screen as named elements

`screen.read_elements` recognizes the text in a screen capture with the operating system's own
OCR and returns it as elements an agent can address by name, for example "text `Save` with its
center at (339, 213)". It is meant for applications that expose no accessibility tree (games,
canvas or custom-drawn UIs, remote sessions, some Electron apps). When `ui.*` elements exist, use
them instead: they are bound to the application's real controls, while recognized text is only
inferred from pixels.

| Platform | Recognizer | Confidence | Requirements |
|---|---|---|---|
| Windows 10/11 | `Windows.Media.Ocr` | estimated (the API reports none) | An OCR-capable language in Settings > Time & language > Language |
| macOS 14+ | Apple Vision (`VNRecognizeTextRequest`) | reported by Vision | Screen Recording consent through the system picker |
| Linux | Tesseract 4/5 | reported by Tesseract | The `tesseract-ocr` package (plus language data for non-English text), pinned in `daemon.toml` (below), and the screenshot portal |

Recognition runs locally. No image or text is sent anywhere.

### Pinning Tesseract on Linux

The broker never looks for Tesseract on `PATH`. Like every helper executable it runs, the owner
names it once by canonical absolute path and SHA-256:

```toml
[text_recognition.tesseract]
executable = "/usr/bin/tesseract"
sha256 = "<output of sha256sum /usr/bin/tesseract>"
```

The digest is checked when the broker starts and again before every recognition, so a replaced
binary is refused. Tesseract starts with an empty environment plus `OMP_THREAD_LIMIT=2` and, if
the broker has it, `TESSDATA_PREFIX`. Without this section `screen.read_elements` reports
`Unavailable` on Linux. Windows and macOS use the system OCR and refuse the section.

## Request

```json
{"query": "Save", "match": "exact"}
```

| Field | Meaning |
|---|---|
| `ref` | Windows: capture this `win:` window from `window.list` without the picker (full resolution), then read it. |
| `capture` | Reuse an earlier image: a `cap:` id from `screen.capture_window` (Windows), or a path returned by this backend's `screen.capture`. Only images in the backend's private artifact directory are accepted. |
| `query`, `match` | Return only elements whose text matches (`contains`, the default, or `exact`). Case and surrounding punctuation are ignored. A match on part of a longer line (`kind: text_span`, for controls drawn next to each other) must keep the query's letter case when `match` is `exact`, so `File` is not taken from a sentence like "a scratch file". |
| `min_confidence` | Drop elements below this confidence (0 to 1). |
| `max_elements` | At most this many elements (default 200, maximum 1000). |
| `include_words` | Add per-word boxes to each element. |
| `detect_boxes` | Look for a rectangle around each text (default `true`). |
| `languages` | Up to four BCP-47 tags, most preferred first. |
| `keep_image` | Keep the capture and return its path, so it can be passed to `capture` again. |

With neither `ref` nor `capture`, the backend asks for a new capture through the system picker or portal dialog.

The command requires the `screen.capture` permission and is approved like a screen capture.

## Result

```json
{
  "engine": "tesseract",
  "provenance": "ocr",
  "fidelity": "visual",
  "image": {"width": 640, "height": 260},
  "coordinate_space": "capture_image_pixels",
  "elements": [
    {
      "id": "text:1",
      "kind": "button_like",
      "name": "Save as",
      "bounds": {"x": 317, "y": 209, "width": 46, "height": 10},
      "control_bounds": {"x": 300, "y": 200, "width": 79, "height": 27},
      "center": {"x": 340, "y": 214},
      "confidence": 0.961,
      "confidence_source": "engine",
      "line": 9
    }
  ],
  "total": 1,
  "truncated": false,
  "matches": 1,
  "ambiguous": false,
  "trust_note": "Text elements are recognized from pixels. ..."
}
```

- **Coordinates** are pixels of the captured image, origin at its top-left corner. On Windows,
  when the image came from a window (`ref` or a `cap:` id), the result includes
  `"capture": {"id": "cap:…"}`. Pass that id with an element's `center` to `pointer.click_at`
  (`{"ref": "win:…", "capture": "cap:…", "x": …, "y": …}`) and the broker maps the point to the
  window, refusing if the window moved or was resized. Each element also carries
  `window_center`, the same point in window frame pixels, and the result reports `image_scale`
  (image pixels per window pixel). `screen.capture_window` reduces large windows by default,
  while `ref` reads at full size; `window_center` is the same in both, and `pointer.click_at`
  accepts it without a capture id. A minimized window is refused at once: restore it first.
- **`kind`** is `text` for a run of words, `text_span` when the query matched some words inside a
  longer run (the box covers just those words), and `button_like` when a rectangle closes around
  the text. Then `control_bounds` is that rectangle and `center` is its center. `button_like` means
  "looks like a control"; buttons, tabs and input fields all qualify, and nothing proves the
  element reacts to a click.
- **Separate controls on one line** (for example `Save as   Cancel` in a dialog footer) become
  separate elements when the gap between them is wider than about one line height.
- **`confidence`** is between 0 and 1. `confidence_source` is `engine` when the recognizer
  reported it and `estimated` when Semwright derived it from the text's shape (Windows). Estimated
  values never exceed 0.85. The estimate lowers runs of one repeated letter (a color palette read
  as `oooooooo`) and letters and digits shuffled together (`c9v`), and ignores interface glyphs
  such as the `>` of a collapsed panel, so a `min_confidence` around 0.6 drops noise and keeps
  labels. It is still a guess about the text, not a measure of the recognizer.
- **`ambiguous`** is `true` when several elements match the query equally well, counting every
  match even when `max_elements` returns fewer. Pick one explicitly; never act on the first one
  blindly.
- **Dark themes.** Box detection lowers its contrast threshold on dark backgrounds, where
  buttons are a fill or border only a few luma steps from the panel. On Windows a second
  recognition pass over a flattened, high-contrast copy of the image adds words the first pass
  missed, such as light-gray values in dark input fields; words both passes read keep the first
  reading.

## Trust

Recognized text sits at the pixel level of the fallback ladder (`route.plan` reports it as
`pixel_input` with `visual` fidelity), below native drivers, application APIs and accessibility.
Text can be misread (`0`/`O`, `l`/`I`), two controls drawn close together can merge, and
recognition says nothing about whether an element is enabled. After acting on a recognized
element, verify the effect, for example by reading the screen again.

## Command line

```sh
semwright screen read-elements --query "Export" --exact
semwright screen read-elements --ref win:... --query "File" --exact   # Windows: one window, no picker
semwright screen read-elements --language es-MX --min-confidence 0.6
```
