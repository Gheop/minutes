# Minutes

[![Bench](https://github.com/Gheop/minutes/actions/workflows/bench.yml/badge.svg?branch=main)](https://github.com/Gheop/minutes/actions/workflows/bench.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Minutes takes the notes of your meetings for you. It records your calls on GNOME, and when the call ends you get a transcript that says who said what, and a summary with the decisions and who does what next. Everything is made on your own computer.

No bot joins the call, and no audio leaves your machine. Minutes listens to your microphone and to what your computer plays, so it works with Teams, Meet, Zoom or anything else that makes sound.

<p align="center"><img src="docs/screenshots/ready.webp" alt="Minutes ready to record: the meeting name, the language, and the Record button" width="320">&nbsp;<img src="docs/screenshots/summary.webp" alt="The summary of a meeting in Minutes: a short summary, the decisions and the action items, each in its own card" width="320">&nbsp;<img src="docs/screenshots/transcript.webp" alt="A transcript in Minutes: each paragraph with its speaker and time, the meetings listed on the left" width="320"></p>

## A meeting with Minutes

**Before the call.** Minutes waits in the background and notices when a call starts: an app that takes your microphone and plays sound for ten seconds. It shows a notification with a Record button and reminds you to tell the others first. It never records on its own.

**During the call.** A red dot and a timer sit in the top bar. The transcript appears as people speak, a few seconds behind them. You can type notes on the side, and mute your microphone in Minutes or in Teams. Connected to Teams, Minutes puts a name on each line as it comes.

**After the call.** About half a minute after you press Stop, the transcript is ready: paragraphs with a speaker and a time, in a folder only your account can read. A summary follows, with the decisions, the action items and who does them, the open questions, and the topics with the time each starts at. Minutes then asks you about the few words it was unsure of, such as a name or an acronym, and remembers your answers for the next meetings.

**If something goes wrong.** A crash, a logout or a power cut loses nothing: the next start offers to finish the transcript of the interrupted recording.

> **Status: early.** Recording, transcription, speakers, the summary, call detection and the top bar extension work and are tested. Renaming speakers in the app and playing a whole meeting back are still to come.

## Quick start

You need GNOME with PipeWire, and a Rust toolchain to build Minutes.

1. Install the build dependencies listed in [Requirements](#requirements).
2. Clone this repository and go into it.
3. Run the installer with the GPU build:

   ```bash
   ./install.sh --features vulkan --autostart
   ```

4. Log out and log in again. This loads the top bar extension.
5. Open Minutes, type a meeting name, and click **Record**.

The first transcript downloads the speech models from Hugging Face.

## Install

### Requirements

To run Minutes, you need:

- PipeWire, with `parec` and `pacat`.
- `ffmpeg` with libopus.
- GTK 4, and libadwaita 1.6 or newer.
- gettext.

To build Minutes, you also need Rust and CMake.

- For the Vulkan build, install the Vulkan headers and `glslc`. On Fedora, install `vulkan-headers` and `glslc`. On Arch, install `vulkan-headers` and `shaderc`.
- For the CUDA build, install the CUDA toolkit. Put `nvcc` on the `PATH`. The toolkit must support your GCC version.

### Install for your user

`install.sh` builds Minutes and installs it in `~/.local`.

```bash
./install.sh                                   # CPU only
./install.sh --features vulkan                 # on the GPU, with Cohere Transcribe 2 (recommended)
CUDAARCHS=86 ./install.sh --features cuda      # whisper on an NVIDIA GPU through CUDA
./install.sh --autostart                       # also start in the background at login
./install.sh --uninstall                       # remove Minutes; meetings and settings stay
```

The installer adds the app, its launcher, its icon, the French translation and the Shell extension. The extension shows after you log out and log in again.

With `--autostart`, Minutes starts at login without a window. It does not use the microphone then. It only watches for calls. The microphone is in use only while the window is open, for the meters, or while a recording goes on. Close the window to hide it and release the microphone.

### Choose a build

Use the Vulkan build, also on an NVIDIA card. It transcribes with Cohere Transcribe 2, 3 to 4 times faster than whisper (see [Cohere Transcribe 2](#cohere-transcribe-2)). On an RTX 2050, it transcribes as fast as CUDA: 42.3 s against 44.4 s for 5 minutes of call, with the same quality. Minutes waiting in the background takes 58 MB instead of 237 MB, because the CUDA libraries fill over 100 MB once loaded.

The Vulkan build also finds the speakers on the GPU, through ONNX Runtime's WebGPU: 2.6 s instead of 15.6 s on the CPU for 5 minutes of call. Its library, `libwebgpu_dawn.so`, goes in `~/.local/lib/minutes`.

Whisper runs on the first dedicated GPU. To pick another one, set `GGML_VK_VISIBLE_DEVICES`. The first transcript after a new build takes about 10 s more, because the driver compiles the shaders once.

With CUDA, set `CUDAARCHS` to the compute capability of your card, for example `86` for an RTX 30 series.

### Install the Shell extension alone

`install.sh` installs the extension for you. To install it alone:

```bash
extension/build.sh --install                  # then log out and log in
gnome-extensions enable minutes@gheop.github
```

The extension shows in the top bar while Minutes records, is paused or writes a transcript. It shows a red dot and the time, with a menu to pause, stop or open Minutes. It stays hidden the rest of the time. It reads the state of Minutes over D-Bus, through the `status` action of the app.

## Use

### Record a call

1. Accept the notification when a call starts, or open Minutes.
2. Type a name for the meeting and choose the language.
3. Tell the other people that you record the call.
4. Click **Record**.
5. Click **Stop** at the end, or leave the call.

Minutes stops by itself when the call ends. It waits about fifteen seconds without the call's sound. With Teams and `teams_debug_port`, it stops within two seconds after you leave the call. While Teams says that the call goes on, a quiet call does not stop the recording. Each automatic stop goes to the journal with its reason.

### Follow the preview during the call

The preview of the transcript shows in the window under the meters. Click the indicator in the top bar to see it there too. What someone still says shows in grey and changes every second. It becomes a line when they pause.

On a two-minute call replayed at its own pace, the grey draft was 1.7 to 1.9 s behind the speech (90th percentile). The finished lines were 3.2 to 3.5 s behind (median of three runs).

The preview is rougher than the final transcript. It does not tell apart several voices on one side. It also tries a hard passage once instead of four times. The `live-sim` branch measures why a live transcript stays below the final one, in `bench/LIVE.md`.

When you stop, Minutes saves the preview as `transcript-preview.md` in the meeting folder. You can copy or open it while the final transcript is made. The preview file stays in the folder.

The preview needs whisper on a GPU (the `vulkan` or `cuda` build). On the CPU, the default model is slower than the call. To get a preview on the CPU, set a smaller model:

```toml
live_model = "small"
```

### Get the transcript soon after Stop

With the preview on the transcript's own model, or on Cohere (see [Cohere Transcribe 2](#cohere-transcribe-2)), Minutes writes most of the final transcript during the call. Every 20 s of speech, whisper transcribes it with the final settings. After Stop, only the last stretches are left, and then the voices are told apart over the whole call.

On two recorded meetings of 57 and 63 minutes, the transcript was ready 31 and 34 s after Stop, instead of 312 and 302 s. The words differ a little from a transcript made at the end: 5 % on one meeting, 24 % on the other. Most differences are "euh", "bah" and "ouais", and commas. If this work fails or falls behind, the transcript after Stop does the rest from the recording.

With the Vulkan install, the voices are told apart during the call too. The speaker model, on the GPU, goes over each batch once it is transcribed, glued as the engine got it; at Stop it goes over what is left, in under two seconds, and the transcript takes those voices as they are. Replaying meetings of 74 and 77 minutes, the transcript was ready 4 s after Stop instead of 58 and 62 s. Given a piece at a time, the model finds exactly what it finds given everything at once, but what it is given differs from what the transcript after the call glues: on the 77-minute meeting 97.3 % of the words got the same voice both ways, on the 74-minute one, with 7 voices on the other side, 76 % of the words, 82 % of the time. That meeting's voices are no surer after the call: started one second later, the same model gave the same voice to 74 % of its time, with each stretch 0.2 s longer to 84 %. Which of the two is right, nothing here tells. The model took about 60 s in all over the 74-minute call, 0.3 to 1.5 s at a time in the preview's thread, 2 s the first time. Replaying 20 minutes at their own pace, the preview's lines came 2.8 s behind the speech at the median and 4.3 s at the 90th percentile, against 2.7 and 4.3 s without it; at worst 10.1 s once, against 5.8 s, in that one run. Replaying 10 minutes, 5.7 s at worst with it as without it. With whisper the model costs as much, and one whisper batch alone can take far longer (67 s once, on a 5-minute replay). With the CPU and CUDA installs, where it would run on the processor, when the speaker model is not downloaded yet, fails, or is more than 5 minutes behind at Stop, the transcript finds the voices over the whole call as before.

### Take notes

While you record, type in the **Notes** field under the buttons: a question, a name, "budget?". Minutes keeps your notes as you type. They go to `notes.md` in the meeting folder, and come first in the summary.

### Read the summary

After the transcript, the **Summary** tab shows a short summary, the decisions, the action items with who does them, the open questions, and the topics with their start time. **Copy** copies the tab that you see.

By default, the summary is written on your computer. [Qwen3.5 4B](https://huggingface.co/Qwen/Qwen3.5-4B) (Apache 2.0) runs in [llama.cpp](https://github.com/ggml-org/llama.cpp) (MIT). Minutes starts llama.cpp for the summary and stops it after, so the GPU memory is free for the next call.

- The first summary needs a click on a button. It downloads 2.8 GB: llama.cpp's Vulkan build (30 MB) and the model. Both are fixed versions, checked against their SHA-256.
- After that, each meeting gets its summary when its transcript is done.
- On an RTX 2050 with 4 GB, an hour of French meeting took 108 and 125 s, with 3.2 GB of GPU memory.
- A meeting longer than an hour and a half is summarized in parts first.
- A new recording stops a summary in progress. Use the button to write it again later.

Check the summary before you send it. On the two meetings tried, the decisions and action items were correct. A name or a date can be wrong when the transcript has it wrong.

### Have Claude Code or Codex write the summary

If [Claude Code](https://docs.anthropic.com/en/docs/claude-code) (`claude`) or [Codex](https://developers.openai.com/codex) (`codex`) is installed, you can choose it in Preferences. It writes the summary through your own account.

They write better summaries. On the bench's demo call, Claude gave each "Remote" the first name said in the call and kept every figure, in 15 s against 25 s for the local model.

The transcript and your notes then go to Anthropic or OpenAI. Make this choice with the people of the meeting in mind. Under each summary, Minutes shows who wrote it. They run with no tools, in an empty folder, and read only what Minutes gives them.

To have one meeting written by another writer, use **Write Again With** under its summary. This does not change the setting. In Preferences, you can also turn the summary off.

### Check the uncertain words

After a meeting, Minutes can show "5 words to check" above the transcript. These are words that whisper was unsure of, or wrote in several ways: names, tools, acronyms. Click **Check…** to see the sentence, hear the moment, and choose:

- **Keep this spelling**, corrected if necessary. Minutes fixes the transcript now. A `fix` line corrects the wrong spellings from now on. The word joins the `prompt`, so whisper expects it in the next meetings.
- **Set aside**. Minutes adds an `ignore` line and does not ask about this word again.

Minutes asks about 10 words a meeting at most. Close spellings of one word come first ("Zabix", "Zabitz"), then the words that whisper was least sure of.

Minutes does not ask about a word that whisper wrote with high confidence, even if the dictionary does not know it (Grafana, Kubernetes). On two real meetings, correct terms like these came out at 0.94 and above, and mistakes below 0.2. The dictionary comes from hunspell, if installed (`hunspell-fr` for French). Without hunspell, Minutes asks only about close spellings. Minutes also skips the words in your settings and the names of the people in the call, so the list gets shorter meeting after meeting.

### Mute your microphone

Click **Mute My Microphone**, in the window or in the top bar menu. While it is on, Minutes records silence on your side. The track keeps its length, so the two sides stay in step. What you say while muted stays out of the preview and the transcript.

### Connect Minutes to Teams

Minutes can read the Teams window if Teams runs with a debugging port. Start teams-for-linux with `--remote-debugging-port`, then set the same port in the config:

```toml
teams_debug_port = 9222
```

Twice a second during a recording, Minutes reads whether you are muted in Teams, your name, who else is in the call, and whose tile Teams lights up. It only reads the page. It never clicks or sends anything. Set the port only if you accept this: the port gives full control of Teams to any program on your computer.

With the port set:

- When you mute yourself in Teams, Minutes records silence on your side too. Teams muting alone stops only what Teams sends, and your microphone still hears you.
- Each preview line from the other side gets the name of the person that Teams showed speaking.
- In the transcript, each voice on the other side gets the name Teams showed during most of its lines (at least three lines, each name used once). Your side gets your name.
- Whisper gets the names of the people in the call, so it spells them as Teams does.
- The meeting folder keeps who Teams showed speaking, in `teams-speaking.json`, with a sample every half second. You can check the voices of the transcript against it.

People who share one room system show as one tile. The transcript then tells their voices apart but does not name them.

A Bluetooth headset such as AirPods gives its microphone only in its headset profile. Teams switches to this profile when a call starts. Outside a call, Minutes hears nothing from the headset. Minutes does not switch the profile itself, because this would bring your music down to phone quality.

### Use one voice at your microphone

Minutes tells apart the voices on each side, so two people at your microphone come out as two. When you are alone, your own voice can split in two as you move or as the room sound changes. To keep your side as one person, set:

```toml
alone_at_mic = true
```

### Rename or delete a meeting

Open the menu at the top right of a meeting:

- **Rename Meeting…** changes the name in the meeting list, in the transcript heading and on the folder. The folder keeps its date in front, for example "202609260930 Theme Picker Review".
- **Delete Meeting…** moves the meeting folder to the trash after you confirm, with the recording, the transcript, the summary and the notes. You can restore it from the trash.
- **Open Meeting Folder** shows the files.

### Use the command line

```bash
minutes MEETING_FOLDER                                    # open a meeting
minutes transcribe MIC_AUDIO COMPUTER_AUDIO               # print a transcript as Markdown
minutes transcribe-file AUDIO_FILE                        # print a transcript of one file
minutes summarize MEETING_FOLDER [--by local|claude|codex] # write a summary
minutes write-up RECORDING_FOLDER [--into FOLDER]         # do what the app does after Stop
```

Only the first command opens a window. The others print their result in the terminal.

## Cohere Transcribe 2

The Vulkan install also builds the library of [CrispASR](https://github.com/CrispStrobe/CrispASR) into `~/.local/lib/minutes/crispasr` (`scripts/build-crispasr.sh`, a few minutes the first time), and Minutes then transcribes with Cohere Transcribe 2 Nano instead of whisper. Its model, 504 MB, is downloaded with the first transcript and checked by SHA-256. CrispASR has its own copy of ggml, newer than whisper's, so the app opens it at run time rather than linking it.

On three French meetings of 74, 77 and 100 minutes, on an RTX 2050, with the same speaker separation and the language detected:

| | whisper large-v3-turbo | Cohere Transcribe 2 Nano |
|---|---|---|
| Transcript made after the call | 358, 501, 660 s | 113, 125, 162 s |
| Work terms of the `prompt` written right | 128, 53, 5 | 130, 54, 8 |

Both gave the same speaker to 98.4 to 99.2 % of the words they both wrote.

- The words of `prompt` and the names of the people in the call are favoured while it decodes, as whisper is prompted with them. On the 74-minute meeting that took the work terms written right from 113 to 126, with 2 written where whisper heard something else. This comes from a change made to CrispASR for Minutes ([CrispASR#642](https://github.com/CrispStrobe/CrispASR/pull/642)), now in CrispASR itself, which the install builds at a fixed commit.
- It knows 14 languages, the 7 of Minutes among them. As it does not say which one it heard, "Detect Automatically" tells the language from the transcript's own words.
- The words to check after a meeting come from its token probabilities, as with whisper. It is surer of itself (8 % of its words below 0.9, against 40 % for whisper), so there are fewer: on 20 minutes of a meeting, 6 instead of 10, half of them the same.
- The preview uses it too, without whisper. Replaying four minutes of a meeting, the finished lines came as soon as with whisper (3.2 to 3.4 s behind the speech at the median), and the grey draft 0.2 to 0.3 s behind instead of 1.6 to 1.7 s (90th percentile).
- It writes the transcript during the call, as whisper does, but 60 s of speech at a time: it carries no context from one batch to the next, and with whisper's 20 s it wrote 124 of the 130 work terms it writes after the call, against 127 with 60 s. Replaying the 74-minute meeting, the transcript was ready 56 s after Stop instead of 121 s, about 50 s of which went to telling the voices apart over the whole call; Cohere worked 82 s in all during it. With the voices told apart during the call too (see [Get the transcript soon after Stop](#get-the-transcript-soon-after-stop)), 4 s after Stop. Replaying 10 minutes at their own pace, the transcript was ready 10 s after Stop, and the preview's lines still came 2.7 s behind the speech at the median.
- It loops now and then on a sentence: a sentence of 3 words or more said again right after itself is dropped. On digital silence (a microphone muted at the system level) it used to invent a sentence over and over; CrispASR now handles it as Cohere's own code does ([CrispASR#643](https://github.com/CrispStrobe/CrispASR/issues/643)), and those stretches are still never given to it.

Whisper is still there: for the languages Cohere does not know, when CrispASR is not installed (the CPU and CUDA installs), and when you turn it off in Preferences or with `engine = "whisper"` in the config. `MINUTES_ENGINE=whisper` does so for one run; the bench keeps to whisper unless `MINUTES_ENGINE=cohere`.

## How it keeps your meetings

### Your data

Recordings and transcripts stay on your computer, in folders that only your account can read. Minutes creates `~/Documents/Meetings` and the recordings in progress under `~/.cache` with mode `700`, since they hold the voices of people who did not choose where they are kept.

Minutes downloads the speech models from Hugging Face at a fixed revision and checks each file against its SHA-256 before use. It refuses and deletes a file that differs. The summary model and llama.cpp are checked the same way. llama.cpp's server listens only on your computer, with a key that Minutes makes for each summary.

Your `prompt`, `fix` and `ignore` lines stay in your config, on your computer.

### Nothing lost

If Minutes stops during a recording (a crash, a logout, a power cut), the raw audio stays in `~/.cache`. At the next start, a banner offers to write its transcript or delete it. When Minutes starts in the background, a notification tells you.

Each track keeps its own time. When a device stops sending sound, for example a headset asleep or taken off, Minutes fills the missed time with silence. The two sides stay in step, and the window says that your microphone sends nothing.

### Call detection

Every three seconds, Minutes looks at the PipeWire graph. An app that takes the microphone and plays sound for ten seconds is in a call: Teams, Meet in a browser or Zoom, with no code for any of them. A video (sound out only) or a voice memo (microphone only) is not a call.

## Configuration

Minutes reads `~/.config/minutes/config.toml`. Preferences writes the summary settings for you, and the words to check write `prompt`, `fix` and `ignore`.

```toml
model = "large-v3-turbo"
prompt = "Budget review with Maya Okafor and Tom Lindqvist: the CAPEX, the SLA, Kubernetes."
fix = "Okafur => Okafor"
```

| Key | Default | What it does |
|-----|---------|--------------|
| `model` | `large-v3-turbo` | The whisper model for the transcript. |
| `engine` | `cohere` where CrispASR is installed | `whisper` keeps whisper where Cohere Transcribe 2 is installed. |
| `live_model` | `model` on a GPU build, none on the CPU | The whisper model for the preview during the call. |
| `prompt` | none | Names and words that whisper should expect, for the whole recording. |
| `fix` | none | `WRONG => RIGHT`: a replacement in the finished transcript. One line for each word. |
| `ignore` | none | A word set aside in the words to check. One line for each word. |
| `summary` | `true` | `false` turns off the summary after each meeting. |
| `summary_by` | `local` | Who writes the summary: `local`, `claude` or `codex`. Minutes uses `local` if the one you set is not installed. |
| `alone_at_mic` | `false` | `true` keeps your side of the call as one person. |
| `teams_debug_port` | none | The debugging port of teams-for-linux, to read the Teams window. |

About `model`: `large-v3-turbo-q5_0` is the same model in 5 bits, a third of the size (574 MB). On one laptop, it made a 42-minute French hearing 6 % faster with the same text, but a 17-minute English meeting 10 % slower, because whisper had to try hard passages again more often. Use it mostly when the GPU is short of memory. `large-v3-turbo-q8_0` (874 MB) lost a passage once in the tests. `tiny` to `large-v3` are the other models that whisper.cpp offers.

About `prompt` and `fix`: on a French meeting, `prompt` brought misspelled work terms from 13 down to 2 in 74 minutes. A word that whisper still gets wrong needs a `fix` line.

## Development

### Build and run from source

```bash
cargo run --release -p minutes                                  # CPU
cargo run --release -p minutes --features vulkan                # GPU
CUDAARCHS=86 cargo run --release -p minutes --features cuda     # NVIDIA GPU; set your card's compute capability
```

### Layout

- `engine/`: recording, transcription, speakers and meeting folders, without GTK, so it runs and is tested without a display. `engine/src/session.rs` is one meeting from Start to transcript.
- `engine/src/calls.rs`: telling a call from the PipeWire graph, tested on graphs in `engine/tests/fixtures/pipewire/`.
- `app/`: the GNOME app in GTK 4 and libadwaita, with translations in `app/po/`.
- `extension/`: the GNOME Shell extension. `status.js` is what it shows for each state, kept apart from the Shell so it can be tested.
- `bench/`: transcript quality (`run.py`, with thresholds) and timing (`perf.py`). `PERF.md` has the numbers.

### Tests

```bash
cargo test --workspace --release        # the window test needs a display, and is skipped without one
gjs -m extension/tests/status.test.js   # what the top bar shows
extension/tests/shell-smoke.sh          # loads the extension into a GNOME Shell with no screen
bench/run.py --ami --check              # transcript and speaker quality against the thresholds
bench/write_up.py                       # what happens after Stop, from the raw tracks to the meeting folder
```

The CI builds and tests without GPU support, because the CUDA toolkit is about 3 GB to install for a job that would only compile. Build with `--features vulkan` (and `--features cuda`) before a release.

Warnings from the app go to the journal: `journalctl --user -t minutes`.

## Credits

Minutes transcribes with [whisper.cpp](https://github.com/ggml-org/whisper.cpp) and tells speakers apart with NVIDIA's [Nemotron 3 Diarization](https://huggingface.co/nvidia/Nemotron-3-Diarization).

## License

MIT. See [LICENSE](LICENSE).

## Changelog

### Unreleased

- The Vulkan install builds CrispASR and transcribes with Cohere Transcribe 2 Nano: the transcript of a 74-minute meeting in 113 s instead of 358 s, with as many work terms right; whisper stays for the other installs and languages, and Preferences or `engine = "whisper"` keeps it
- The words of `prompt` and the names in the call are favoured as Cohere decodes
- The preview uses Cohere too: drafts 0.2 to 0.3 s behind the speech instead of 1.6 to 1.7 s
- Cohere also writes the transcript during the call: a 74-minute meeting is ready 56 s after Stop instead of 121 s
- With the Vulkan install, the voices are told apart during the call too: that meeting is ready 4 s after Stop
- A meeting records the model that made its transcript, Cohere's included
- The Vulkan build works again from a new clone with Cargo 1.100, whose new folder layout made ONNX Runtime's build stop and leave out the WebGPU library: ort 2.0.0-rc.15, the speakers found unchanged
- `install.sh` works on a new account, where `~/.local/share/applications` does not exist yet
- With Teams, the meeting folder keeps who Teams showed speaking (`teams-speaking.json`), to check the transcript's voices against
- rustls 0.23.46, for its security fixes in the downloads
- A summary by Claude ran Claude Desktop instead of Claude Code when the app, started with the session, did not see `~/.local/bin`, and kept Claude Desktop's log as the summary: Minutes now looks for Claude Code where it installs itself, and takes no other `claude`

### v0.16.3 — Virtual machines are not calls (2026-10-16)

- A virtual machine (QEMU, GNOME Boxes, VirtualBox, VMware) opens the microphone and the speakers for its guest, and was taken for a call: Minutes no longer offers to record it

### v0.16.2 — Saying when the preview falls behind (2026-10-15)

- When the preview is more than 30 s behind the call, the window says what whisper runs on: most often the integrated GPU or the processor because the usual GPU went missing, as after a graphics driver update until the computer restarts

### v0.16.1 — Transcript right after Stop (2026-10-15)

- After Stop, the transcript starts at once: the audio is saved alongside it, its files encoded side by side, where a 1 h 40 call used to wait 4 min first

### v0.16.0 — Renaming a meeting (2026-10-13)

- Rename Meeting… in the meeting's menu: the name changes in the list, in the transcript's heading and on the folder, which keeps its date

### v0.15.0 — Summaries by Claude or Codex, and deleting a meeting (2026-10-13)

- Preferences: whether a summary is written after each meeting, and by whom: this computer, or Claude Code or Codex when installed, which write better summaries through your own account but send the transcript and your notes to Anthropic or OpenAI
- Under each summary, who wrote it, and Write Again With to have another write it
- Delete Meeting… in the meeting's menu: after you confirm, the meeting goes to the trash with all its files; Open Meeting Folder shows them

### v0.14.0 — Notes and a summary (2026-10-13)

- A Notes field while recording: what you type is kept as you type it, and goes to the meeting folder
- A Summary tab next to the transcript: the decisions, the action items with who does them, the open questions and the topics, written on your computer from the transcript and your notes, in about 2 minutes for an hour of meeting
- The first summary downloads llama.cpp and the model that writes it (2.8 GB) when you ask for it; after that each meeting gets one on its own
- `minutes summarize <meeting folder>` from the command line
- The README's pictures are in English

### v0.13.0 — The transcript ready after the call (2026-10-09)

- The call is transcribed as it goes on, with the transcript's own settings: on two recorded meetings of about an hour, the transcript was ready about 30 s after Stop instead of 5 minutes
- The preview's lines come about half a second later than before (3.2 to 3.5 s behind the call, median), the price of aligning word times as the transcript needs them; the grey draft is as quick as before
- Only with the transcript's own model in the preview: with a smaller `live_model`, or on the CPU, the transcript is made after the call as before

### v0.12.1 — Faint voices kept (2026-10-08)

- A faint but clear voice on the other side of a call, or in an imported file, was dropped whole: tracks speaking under a set level were taken for noise. Speech is now told from noise by how far it stands above its own pauses, and brought up as far as it needs. On 120 French sentences, 2 dropped before are transcribed and the error rate went from 8.9 % to 7.1 %
- Your own microphone keeps the earlier rule: bringing it up that far would bring up the other people's voices that leak into it too

### v0.12.0 — Words to check (2026-09-29)

- After a meeting, "N words to check" above the transcript: the words whisper was unsure of or wrote several ways, at most 10, each with its sentence and a button to hear it
- Keep a spelling and the transcript is fixed, and the next meetings get it right; set a word aside and it is not asked again. Everything goes to your settings, on your computer
- Right technical terms whisper wrote sure of itself (Grafana, Kubernetes) are not asked, nor the names of the people in the call

### v0.11.2 — A headset connected mid-call (2026-09-29)

- When the microphone or the computer sound sends nothing for 5 s during a recording, Minutes listens to it again, on the device in use now: connecting AirPods after the call started had frozen the computer sound, and the live preview with it. The gap is filled with silence, so both tracks stay in step, and the journal says so

### v0.11.1 — No meeting written over (2026-09-28)

- Two recordings started in the same minute with the same title each keep their folder: the second one is named "… 2" instead of replacing the first

### v0.11.0 — Who said it (2026-09-28)

- With Teams, the other side's lines are named after the person Teams shows speaking: in the preview as they come, and in the transcript for each voice found
- Whisper is told the names of the people in the call, and the `prompt` of your settings now counts for the whole meeting instead of its first half minute: 2 work terms misspelled instead of 13 over 74 minutes of a French meeting
- A call gone quiet, everyone muted or waiting to start, no longer stops the recording while Teams says the call goes on; each automatic stop is written to the journal with its reason
- Cancel stops waiting at once, even while the speech model loads; the audio is kept
- Whisper no longer loads while the speakers are found on the GPU, which hung once
- Subtitle credits whisper makes up ("Sous-titrage Société Radio-Canada") go also when they end a real sentence
- The top bar preview wraps its lines instead of cutting them, joins what one person says in a row into one paragraph, and opens on the newest line; it no longer throws an error while the menu is closed
- GTK's debug messages no longer fill the journal

### v0.10.1 — Lighter models to choose from (2026-09-28)

- `model = "large-v3-turbo-q5_0"` or `"large-v3-turbo-q8_0"` picks large-v3-turbo in 5 or 8 bits (574 or 874 MB instead of 1.6 GB), checked by SHA-256 like the others; the default model does not change (see Configuration for when they help)

### v0.10.0 — Speakers on the GPU (2026-09-28)

- With the Vulkan build, the speakers are found on the GPU, through ONNX Runtime's WebGPU: 2.6 s instead of 15.6 s for 5 minutes of call, so the transcript is ready in 27.8 s instead of 42.1 s, with exactly the same speakers
- `install.sh` puts the WebGPU library in `~/.local/lib/minutes`, where Minutes looks for it

### v0.9.1 — A steadier preview (2026-09-27)

- The preview's lines fall behind less after a passage whisper found hard: 4.7 s behind the call at the 90th percentile instead of 5.0 s, 5.5 s at worst instead of 6.2 s

### v0.9.0 — Light at rest (2026-09-27)

- The Vulkan build is now the recommended one, NVIDIA cards included: Minutes waiting in the background takes 58 MB instead of 237 MB with CUDA, a transcript is ready slightly sooner (42.3 s against 44.4 s for 5 minutes of call), and quality and the live preview are the same
- Whisper runs on the dedicated GPU even when the integrated one is listed first (on an Intel Arc laptop it was four times slower)
- `bench/idle.py` and `bench/preview.py` measure the memory at rest and the delay of the preview

### v0.8.1 — Problems you can find (2026-09-27)

- Warnings go to the journal (`journalctl --user -t minutes`) instead of being lost when Minutes runs in the background
- A track that cannot be written, a failed preview or a missing `parec` now leave a warning
- The top bar menu no longer throws an error when the screen locks while the preview updates
- `minutes write-up <folder>` does what the app does after Stop, and the CI checks it on a recorded call

### v0.8.0 — Minutes under its own name (2026-09-27)

- The config, the downloaded models and the recordings waiting in the cache move to `minutes` folders at the first start; nothing is downloaded again
- The interface Minutes was forked from is removed, with its AI chapters, its actions and its packaging
- The bench runs the `minutes` binary, with the same scores

### v0.7.2 — A preview that keeps up (2026-09-27)

- The live preview no longer slows down as a call goes on: finding speech took a second per look after 16 minutes, it now takes a few milliseconds after an hour
- Its memory stays flat instead of growing with the length of the call
- The lines it writes are the same as before

### v0.7.1 — Safer data (2026-09-27)

- Models are downloaded at a fixed revision and refused unless their SHA-256 matches
- Meeting and recording folders are readable by your account alone
- Names read from Teams can no longer break or forge lines of a transcript

### v0.7.0 — Nothing lost (2026-09-27)

- A recording interrupted by a crash, a logout or a power cut is found at the next start, to recover or delete
- When a headset stops sending sound, the time it missed is filled with silence, so both sides stay in step
- The window says when your microphone sends nothing during a recording

### v0.6.1 — One voice at your microphone, names without the Participants panel (2026-09-26)

- `alone_at_mic = true` keeps your side as one person instead of splitting your voice in two
- With Teams, the other person's name is found on the stage when the Participants panel is closed
- Lines whisper invents on silence, like "Sous-titrage Société Radio-Canada", are left out
- The preview saved at Stop uses the names Teams gave

### v0.6.0 — The preview follows the speech (2026-09-26)

- What someone is still saying shows greyed in the preview, a second behind at most, and becomes a line once they pause
- Finished lines come about 2 to 3 seconds after the sentence ends
- Whisper runs about five times faster for the preview, and no longer repeats itself in it

### v0.5.0 — A faster preview, and stopping when the call ends (2026-09-26)

- The preview runs about 4 seconds behind the call instead of 10 to 20: it looks twice a second and cuts someone talking on at a pause
- The recording stops by itself when the call ends, within two seconds of leaving a Teams call
- With Teams, your name and the other person's are found even when the call view hides your profile picture

### v0.4.0 — Mute your microphone, here or in Teams (2026-09-26)

- **Mute My Microphone** records silence on your side, in the window and in the top bar menu
- With `teams_debug_port`, muting yourself in Teams mutes your side in Minutes too
- With Teams, the preview and the transcript show your name and the other person's in a call between two

### v0.3.0 — Installed, and waiting for calls in the background (2026-09-26)

- `install.sh` installs Minutes for your user, with its launcher, icon, translation and Shell extension
- `--autostart` starts Minutes at login in the background, to notice calls without a window
- The microphone is only in use while the window is open or a recording goes on
- Closing the window of a Minutes started in the background hides it; call detection goes on

### v0.2.0 — A preview of the transcript during the call (2026-09-26)

- While recording, a preview of the transcript is written a few seconds behind the call, in the window and in the top bar menu
- At Stop, the preview is saved at once, to copy or open while the final transcript is made
- The final transcript is still made from the whole recording, with the same quality as before
- `live_model` in the config sets a smaller model for the preview on computers without a GPU

### v0.1.0 — A GNOME app (2026-09-26)

- New GNOME interface in GTK 4 and libadwaita: the meetings on the left; getting ready, recording, writing the transcript and reading it on the right
- In English and French
- A GNOME Shell extension shows the recording in the top bar, with pause and stop, and a notification says when the transcript is ready
- GPU transcription on NVIDIA cards with the `cuda` feature
- `prompt` and `fix` in the config for names and words whisper gets wrong
- Speakers are found only where someone speaks: a call is transcribed 15 to 30 % faster, with the same quality
- The whisper model loads while the speakers are found
- Call detection: an app that takes the microphone and plays sound is a call; Minutes offers to record it, and to stop when it ends
- No more "unknown language" warning when nothing was said
