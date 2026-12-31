# Interface languages

Open **Settings** in the sidebar to find the **Language** selector, which offers **System default**, **English**, **Français** and **Español**. A selection applies immediately to the open workspace and tray menus, including during support, and is saved for future launches. It preserves the current session, live stream, selected tab, table selection/column layout and entered text. Each PC selects its own language independently.

**System default** reads the Windows display language with `GetUserDefaultUILanguage`. French and Spanish regional variants select the corresponding translation. English and unsupported languages use English. Windows display-language changes made outside the app are detected on its next launch.

| Windows language | Interface |
| --- | --- |
| French, including `fr-FR` and `fr-CA` | French |
| Spanish, including `es-ES` and `es-MX` | Spanish |
| English, including `en-US` and `en-GB` | English |
| Other or invariant language | English |

The installer also detects the Windows display language and falls back to English without displaying a language-selection dialog. Numbers, dates and times in the app retain Windows regional formatting. Native Windows file dialogs follow Windows' installed language resources.

For troubleshooting or translation review, the optional GUI launch argument `--ui-language fr-CA`, `--ui-language es-MX` or `--ui-language en-GB` overrides the saved preference for that launch. Unsupported or invalid override values fall back to English. Ordinary launches require no argument. Choosing a language in **Settings** saves it in `language.json` under the user's Remote Debugger data directory. Missing, corrupt or unknown saved preferences use System default. If saving fails, the language still applies immediately and the footer reports the failure. If the desktop app is already running, another launch restores that instance and keeps its current language.

The desktop instance identity is shared across executable paths for each Windows user/session. CLI, service and elevated helper entry points run independently. The isolated Lab can represent separate PCs inside one guest only through the existing `--loopback-only` mode with separate explicit data roots. Normal launches share one instance even when different data directories are supplied. A current-user-only local pipe activates the existing workspace; it has no network listener. Run `./scripts/Test-HyperV.ps1 -Role SingleInstance` for concurrent startup, preserved state, tray/foreground restoration, CLI coexistence, normal Quit and crash recovery checks.

Navigation, pairing, session states, countdowns, transfers, validation messages, table captions, accessible field names and tray menus are translated. The product name, diagnostic operation identifiers, CLI syntax, JSON field names, paths and remote diagnostic output retain their original values. Technical exception details supplied by Windows or a remote peer are displayed as received.

## Maintaining translations

`src/native/assets/Strings.resx`, `Strings.fr.resx` and `Strings.es.resx` contain the English, French and Spanish catalogs. `src/native/desktop/build.rs` compiles them into a sorted Rust table. Keep the keys and numbered format placeholders in sync across all three files, including numeric and time format specifiers.

`Language::resolved` in `src/native/desktop/src/preferences.rs` resolves the system setting. `Language::lookup` falls back to English for empty translations. The desktop applies the selected language to its own captions and preserves editable content and peer data.

Run `./scripts/Test-Unit.ps1` to check the packaged catalogs, format arguments and saved preferences. For the historical WinForms guest checks, [build the optional compatibility Lab](ACCEPTANCE_MATRIX.md) before running `./scripts/Test-HyperV.ps1 -Role Localization` or `-Role SingleInstance`.
