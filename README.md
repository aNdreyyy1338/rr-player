# RR Player

Ein schlanker, dunkler Desktop-Player für die Streams von [Radio Record](https://www.radiorecord.ru/).

- Alle Sender mit Original-Logos, automatisch aktuell gehalten über die Radio-Record-API
- „Jetzt läuft“ für jeden Sender in der Liste, dazu das Cover des aktuellen Titels
- Suche über Sender, Interpret und Titel; Filter nach Genre oder Favoriten
- Drei Stream-Qualitäten (AAC+ 32 / 64 / 96 kbps), automatische Neuverbindung bei Abbrüchen
- Tray-Icon: Minimieren legt den Player in den Infobereich, der Tooltip zeigt den aktuellen Titel
- Merkt sich Lautstärke, Favoriten, letzten Sender (spielt beim Start weiter) und Fensterposition

## Ressourcenverbrauch

Gemessen unter Windows 11 (Release-Build, während der Wiedergabe):

| | |
|---|---|
| RAM (privat) | ~16 MB |
| CPU im Leerlauf / minimiert | ~1–1,5 % eines Kerns (Dekodierung + Audio) |
| Programmdatei | ~6,4 MB, keine Runtime oder DLLs nötig |

Die Oberfläche nutzt keine GPU: Ein leeres OpenGL-Fenster brauchte auf dem Testrechner
allein durch den Grafiktreiber schon ~94 MB RAM. Stattdessen zeichnet ein kleiner
CPU-Rasterizer (`src/render.rs`) in einen GDI-Framebuffer und nur dann, wenn sich
tatsächlich etwas geändert hat.

## Bauen

Voraussetzungen: Rust (stable) und die MSVC-Build-Tools (für den mitgelieferten fdk-aac-Decoder).

```sh
cargo build --release
# -> target/release/rr-player.exe
```

## Bedienung

| Taste | Aktion |
|---|---|
| `Leertaste` | Abspielen / Stopp |
| `Strg+F` | Suche |
| `Esc` | Suche leeren |
| Mausrad über Lautstärke | Lautstärke ändern |
| Klick auf Stern | Favorit an/aus |

Im Infobereich der Taskleiste (Icon orange = spielt, grau = gestoppt):

| Maus | Aktion |
|---|---|
| Linksklick | Fenster anzeigen bzw. wieder in den Tray legen |
| Mittelklick | Abspielen / Stopp |
| Rechtsklick | Menü: Fenster anzeigen, Abspielen/Stopp, Beenden |

Minimieren legt das Fenster in den Tray (kein Taskleisten-Button); das Schließen-Kreuz beendet
den Player wie bisher.

## Daten

| Was | Wo |
|---|---|
| Einstellungen, zwischengespeicherte Senderliste | `%APPDATA%\rr-player\` |
| Logo-Cache | `%LOCALAPPDATA%\rr-player\logos\` |

Die Senderliste wird beim Start und alle 6 Stunden neu geladen, „Jetzt läuft“ alle
15 Sekunden (pausiert, wenn das Fenster minimiert ist und nichts spielt). Geänderte
Logos werden an ihrer URL erkannt und neu geladen, alte Cache-Dateien entfernt.

## Aufbau

| Modul | Aufgabe |
|---|---|
| `main.rs` | Fenster (winit), Event-Loop, Frame-Pacing, Neuzeichnen nur bei Änderungen |
| `render.rs` | CPU-Rasterizer für egui-Meshes (Kantenglättung, Texturen, Mipmaps) |
| `app.rs` | Oberfläche (egui) |
| `audio.rs` | HTTP-Stream → ADTS/HE-AAC-Decoder (fdk-aac) → Ringpuffer → WASAPI (cpal) |
| `api.rs` | Radio-Record-API, Cache der Senderliste, Hintergrunddienst |
| `images.rs` | Logo-/Cover-Loader mit Festplatten-Cache |
| `theme.rs` | Farben, Schriften (Segoe UI aus dem System), Icons |
| `tray.rs` | Tray-Icon und Kontextmenü (direkt über Win32, ohne zusätzliches Crate) |

## Tests

```sh
cargo test --release                            # Korrektheit des Renderers
cargo test --release -- --ignored --nocapture   # Live-Tests (Netzwerk, Audio) und Benchmarks
```

## Lizenzhinweis

HE-AAC wird mit der Fraunhofer-FDK-AAC-Bibliothek dekodiert (über das Crate `fdk-aac`),
die eine eigene Lizenz hat. Für den privaten Gebrauch ist das unproblematisch; vor einer
Weitergabe die FDK-Lizenz prüfen.
