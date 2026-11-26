<p align="center">
  <img src="docs/banner.svg" alt="FlowState: dictation that never leaves your machine" width="100%">
</p>

# FlowState

Dictation that never leaves your machine.

Press a key, speak, and the text appears where your cursor was. Free, open source, and everything happens on your own machine.

Built for the Entrepreneurship School at NTNU. FlowState works for anyone who wants to dictate in Norwegian without sending audio to someone else's server. The app is a fork of [Handy](https://github.com/cjpais/Handy) by CJ Pais, with Norwegian defaults.

## Why this instead of the cloud services?

We reverse-engineered Wispr Flow 1.6.1174 to be sure of the difference. Their app encodes your audio to Opus locally and streams it to `api.wisprflow.ai` for transcription, and it ships with three analytics stacks built in: Sentry, PostHog and Amplitude.

FlowState sends nothing about you.

- Audio, text and metadata are never sent anywhere. No account, no telemetry, no crash reports.
- The only outgoing request is the update check: the app asks GitHub whether a newer version exists. It sends no identifier, no audio and no text, and it can be turned off completely in Settings.
- History lives in a local database on your machine, and can be turned off completely.
- The model is downloaded once from Hugging Face, and after that everything works offline.

## Norwegian out of the box

- A Norwegian (Bokmål) interface ships with the app, and English is available too.
- The models support Bokmål and Nynorsk, with automatic language detection.
- The dictionary starts empty. Add your own words in Settings and the model will spell names and technical terms correctly.

## Models

The default is `whisper-large-v3-turbo` (0.89 GB). It scored 6.1% errors on Norwegian and 1.0% on English in our own test, and takes about one second for five seconds of speech. If you want faster English, pick Parakeet. The method and all the numbers are in [docs/model-benchmark.md](docs/model-benchmark.md).

## How it works

1. Press the shortcut (default: hold and release) and speak
2. VAD (Silero) filters out the silence, and Whisper or Parakeet V3 turns the audio into text, locally
3. The text is pasted into the app you were in

Want more than raw text? Post-processing can run a local language model over what you said: "Clean up the note" fixes punctuation and filler words, "Action items" produces a summary and a task list from a group session. On Macs with Apple Silicon, Apple Intelligence runs directly on the machine. On Windows you set up [Ollama](https://ollama.com) once, then point FlowState at `localhost:11434`. Cloud services can be switched on manually if you want them, but they are never on by default.

## CLI: meeting notes into Claude and ChatGPT

Wispr lets you use your notes in Claude and ChatGPT, through their cloud. FlowState gives you the same without a cloud: four read commands in the same binary as the app, which read FlowState's own data.

Why a CLI and not MCP: every MCP tool schema is sent in every single request, while a command costs almost nothing. Anthropic measured one workflow at 150,000 tokens via tool schemas against 2,000 for the same job with code-based calls.

```bash
flowstate meetings --limit 20            # meetings, newest first
flowstate meeting 42                     # one meeting with transcript and notes
flowstate transcript 42                  # plain transcript, meeting or dictation
flowstate search "accounting" --limit 20 # search titles and texts
```

`--json` on all four gives machine-readable output. The commands live in the installed app:

```bash
~/Applications/FlowState.app/Contents/MacOS/flowstate meetings --json
```

**Connect to Claude or ChatGPT:** open **Settings → Integrations** and press "Copy to Claude". The block you get is ready to paste, with the right path for your machine:

```
I use FlowState locally. You can read my meetings with these commands:
  <binary path> meetings --limit 20 --json
  <binary path> meeting <id> --json
  <binary path> transcript <id> --json
  <binary path> search "<word>" --json
Use them when I ask about my meetings. Everything is local.
```

The database is opened read-only (`SQLITE_OPEN_READ_ONLY`), and there are no write commands. The CLI cannot change your history. More in [docs/cli.md](docs/cli.md).

## Requirements

- macOS 14+ (Apple Silicon recommended) or Windows
- First launch downloads a model (0.5–1.5 GB) from Hugging Face. After that everything works offline.

## Build from source

```bash
bun install
bun run tauri dev     # development run
bun run tauri build   # DMG/MSI
```

You need [Bun](https://bun.sh), Rust (latest stable) and CMake.

## Roadmap

- **v1.0** Rebrand, Norwegian i18n, ES word list, local LLM as the default choice, update notification on by default
- **v1.1** Meeting mode: long recordings of group sessions, transcript window, points and action items via a local model
- **v1.2** Export to contac (MCP) for the contact log in ES

## Credits

FlowState would not exist without [Handy](https://github.com/cjpais/Handy) (MIT) by CJ Pais and the community around it, nor without transcribe-cpp, ggml and Whisper. Handy is under feature freeze upstream, so the ES adaptations live here in the fork. We pull in upstream fixes regularly.

Meeting recording with system audio (the machine's own sound, e.g. the other end of a Zoom call) follows the setup of [anarlog](https://github.com/milirsch/anarlog) (MIT): a CoreAudio process tap in a private aggregate device, read via [cidre](https://github.com/yury/cidre) (MIT). No virtual audio driver, no sidecar process, no permission dialog. See `NOTICE` and `research/2026-10-27-systemlyd-tcc.md`.

## License

MIT, same as upstream. See `LICENSE`.
