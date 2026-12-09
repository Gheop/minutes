# Minutes

A meeting recorder and transcriber for GNOME. It records your microphone and what your computer plays as two tracks, and when the meeting ends you get a transcript with who said what and a summary of what was decided, both made on your own machine.

No bot joins the call and no audio leaves your computer. It works with Teams, Meet, Zoom or anything else that plays sound, because it listens to your devices, not to the meeting service.

> **Status: early.** The engine records, transcribes and tells speakers apart, and is tested. The GNOME app records, transcribes, shows the transcript and writes a summary; a Shell extension shows it in the top bar. It notices calls and offers to record them. Renaming speakers and playback are still to come.

<p align="center"><img src="docs/screenshots/ready.webp" alt="Minutes ready to record: the meeting name, the language, and the Record button" width="320">&nbsp;<img src="docs/screenshots/summary.webp" alt="The summary of a meeting in Minutes: a short summary, the decisions and the action items, each in its own card" width="320">&nbsp;<img src="docs/screenshots/transcript.webp" alt="A transcript in Minutes: each paragraph with its speaker and time, the meetings listed on the left" width="320"></p>

## Where it comes from

Minutes starts from [omarchy-meeting-recorder](https://github.com/jankeesvw/omarchy-meeting-recorder) by Jankees van Woezik, a recorder built for Omarchy and Hyprland. Its engine is kept: two-track capture through PipeWire, echo removal, local transcription with [whisper.cpp](https://github.com/ggml-org/whisper.cpp), speaker diarization with NVIDIA's [Nemotron 3 Diarization](https://huggingface.co/nvidia/Nemotron-3-Diarization), crash recovery and the benchmark suite. The git history is kept too, so fixes made there can be brought here with `git cherry-pick`.

What Minutes changes:

- **A native GNOME app** in GTK 4 and libadwaita, following the GNOME Human Interface Guidelines, translated with gettext (English and French first).
- **A GNOME Shell extension**: recording state in the top bar, controls, and a notification when a transcript is ready.
- **Call detection**: when an app opens the microphone and plays sound for a while, Minutes offers to record. It asks; it does not start on its own, because the other people in the call have to know they are recorded.
- **Real names for the other side**, taken from the meeting app where it exposes them (Teams first), instead of "Remote 1" and "Remote 2".
- **GPU transcription** through Vulkan (any recent GPU) or CUDA (NVIDIA), with Cohere Transcribe 2 in the Vulkan install, 3 to 4 times faster than whisper, and a glossary for names and jargon the models get wrong.

## Install

```bash
./install.sh                                   # for your user, in ~/.local
./install.sh --features vulkan                 # on the GPU, with Cohere Transcribe 2
CUDAARCHS=86 ./install.sh --features cuda      # whisper on an NVIDIA GPU through CUDA
./install.sh --autostart                       # also start in the background at login
./install.sh --uninstall
```

It installs the app with its launcher, icon and French translation, and the Shell extension, which shows up after you log out and back in. With `--autostart`, Minutes starts at login without a window and without touching the microphone: it only watches for calls, to offer recording them. The microphone is used while the window is open (for the meters) or a recording goes on; closing the window hides it and lets the microphone go.

## Build and run

```bash
cargo run --release -p minutes                                  # CPU
cargo run --release -p minutes --features vulkan                # GPU
CUDAARCHS=86 cargo run --release -p minutes --features cuda     # NVIDIA GPU; set your card's compute capability
```

It needs PipeWire with `parec` and `pacat`, `ffmpeg` with libopus, GTK 4 and libadwaita 1.6 or newer, gettext, and Rust and CMake to build. The Vulkan build needs the Vulkan headers and `glslc` (`vulkan-headers` and `glslc` on Fedora, `vulkan-headers` and `shaderc` on Arch); the CUDA build needs the CUDA toolkit with `nvcc` on the `PATH`, recent enough for your GCC.

The Vulkan build also finds the speakers on the GPU, through ONNX Runtime's WebGPU (Vulkan underneath): 2.6 s instead of 15.6 s on the CPU for 5 minutes of call. Its library, `libwebgpu_dawn.so`, is installed in `~/.local/lib/minutes`.

Prefer Vulkan, also on an NVIDIA card. On an RTX 2050 it transcribes as fast as CUDA (42.3 s against 44.4 s for 5 minutes of call) with the same quality, and the instance waiting in the background takes 58 MB instead of 237 MB: the CUDA libraries fill over 100 MB as soon as they are loaded. Whisper runs on the first dedicated GPU; `GGML_VK_VISIBLE_DEVICES` picks another. The first transcript after a new build takes about 10 s longer, while the driver compiles the shaders once.

`minutes <meeting folder>` opens a meeting. `minutes transcribe <mic> <computer>` and `minutes transcribe-file <audio>` print a transcript as Markdown without opening a window.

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
- It writes the transcript during the call, as whisper does, but 60 s of speech at a time: it carries no context from one batch to the next, and with whisper's 20 s it wrote 124 of the 130 work terms it writes after the call, against 127 with 60 s. Replaying the 74-minute meeting, the transcript was ready 56 s after Stop instead of 121 s, about 50 s of which went to telling the voices apart over the whole call; Cohere worked 82 s in all during it. With the voices told apart during the call too (see below), 4 s after Stop. Replaying 10 minutes at their own pace, the transcript was ready 10 s after Stop, and the preview's lines still came 2.7 s behind the speech at the median.
- It loops now and then on a sentence: a sentence of 3 words or more said again right after itself is dropped. On digital silence (a microphone muted at the system level) it used to invent a sentence over and over; CrispASR now handles it as Cohere's own code does ([CrispASR#643](https://github.com/CrispStrobe/CrispASR/issues/643)), and those stretches are still never given to it.

Whisper is still there: for the languages Cohere does not know, when CrispASR is not installed (the CPU and CUDA installs), and when you turn it off in Preferences or with `engine = "whisper"` in the config. `MINUTES_ENGINE=whisper` does so for one run; the bench keeps to whisper unless `MINUTES_ENGINE=cohere`.

## Preview during the call

While Minutes records, it writes a preview of the transcript as the call goes on: in the window under the meters, and in the top bar when you click the indicator. What someone is still saying shows greyed, redrawn every second, and turns into a line of its own once they pause. Replaying a two-minute call at its own pace, the grey draft ran 1.7 to 1.9 s behind the speech at most (90th percentile), and the finished lines 3.2 to 3.5 s (median, three runs).

It is rougher than the transcript made at the end: it finds speech on what has been heard so far, does not tell voices on one side apart, and gives whisper a window fitted to a few seconds of speech with one second try instead of four when a piece decodes badly. A line said again word for word among the last few on its side is dropped, since whisper sometimes gives back the text before it. Why a live transcript as good as the final one was not reached is measured on the `live-sim` branch, in `bench/LIVE.md`.

When you stop, the preview is saved at once as `transcript-preview.md` in the meeting folder, to copy or open while the real transcript is made. That one replaces nothing: the preview stays in the folder.

The real transcript is mostly made during the call too. When the preview runs the transcript's own model, or Cohere (see above), the same thread hands whisper each side's finished stretches, 20 s of speech at a time, with the settings of the transcript after the call and with word times aligned, and keeps the words in `live.json` in the recording's folder. After Stop only the last stretches are left, then the voices are told apart over the whole call as before. Replaying two recorded meetings of 57 and 63 minutes, the transcript was ready 31 and 34 s after Stop instead of 312 and 302 s; whisper worked 348 and 289 s in all during each call, a few seconds every half minute. The gains and noise floors are those known when each batch goes, so the words differ a little from a transcript made at the end: on the second meeting 5 % of them, on the first 24 %, mostly "euh", "bah" and "ouais" kept and commas placed differently, and a sentence said twice that the transcript made at the end wrote once. If that work fails or falls behind, the transcript after Stop does the rest from the recording, as before.

With the Vulkan install, the voices are told apart during the call too. The speaker model, on the GPU, goes over each batch once it is transcribed, glued as the engine got it; at Stop it goes over what is left, in under two seconds, and the transcript takes those voices as they are. Replaying meetings of 74 and 77 minutes, the transcript was ready 4 s after Stop instead of 58 and 62 s. Given a piece at a time, the model finds exactly what it finds given everything at once, but what it is given differs from what the transcript after the call glues: on the 77-minute meeting 97.3 % of the words got the same voice both ways, on the 74-minute one, with 7 voices on the other side, 76 % of the words, 82 % of the time. That meeting's voices are no surer after the call: started one second later, the same model gave the same voice to 74 % of its time, with each stretch 0.2 s longer to 84 %. Which of the two is right, nothing here tells. The model took about 60 s in all over the 74-minute call, 0.3 to 1.5 s at a time in the preview's thread, 2 s the first time. Replaying 20 minutes at their own pace, the preview's lines came 2.8 s behind the speech at the median and 4.3 s at the 90th percentile, against 2.7 and 4.3 s without it; at worst 10.1 s once, against 5.8 s, in that one run. Replaying 10 minutes, 5.7 s at worst with it as without it. With whisper the model costs as much, and one whisper batch alone can take far longer (67 s once, on a 5-minute replay). With the CPU and CUDA installs, where it would run on the processor, when the speaker model is not downloaded yet, fails, or is more than 5 minutes behind at Stop, the transcript finds the voices over the whole call as before.

It needs whisper on a GPU (the `cuda` or `vulkan` build). On the CPU the usual model is slower than the call, so there is no preview unless you set a smaller model for it:

```toml
live_model = "small"
```

## Notes and summary

While Minutes records, a Notes field under the buttons takes what you type: a question to settle, a name, "budget?". The notes are kept as you type, and go to `notes.md` in the meeting folder.

After the transcript, a Summary tab shows the minutes of the meeting: a short summary, the decisions, the action items with who does them, the open questions, and the topics with the time each starts at. Your notes come first in it. Copy takes the tab you are on.

The summary is written on your computer by [Qwen3.5 4B](https://huggingface.co/Qwen/Qwen3.5-4B) (Apache 2.0) in [llama.cpp](https://github.com/ggml-org/llama.cpp) (MIT), started for the summary and stopped after it, so it leaves the GPU's memory to the next call. The first summary is asked for with a button, as it downloads 2.8 GB: llama.cpp's own Vulkan build (30 MB) and the model; both are fixed versions checked against their SHA-256. After that, every meeting gets its summary once its transcript is done. On an RTX 2050 with 4 GB, an hour of French meeting took 108 and 125 s, with 3.2 GB of the GPU's memory. A meeting longer than an hour and a half is summarized in parts first. Starting a recording stops a summary being written; the button writes it again later.

It is a draft to check: on the two meetings it was tried on, the decisions and the action items were the ones said, but a name or a date can come out wrong when the transcript has them wrong.

When [Claude Code](https://docs.anthropic.com/en/docs/claude-code) (`claude`) or [Codex](https://developers.openai.com/codex) (`codex`) is installed, Preferences can have it write the summaries instead, through your own account. They write better ones: on the bench's demo call, Claude gave each "Remote" the first name said in the call and kept every figure, in 15 s where the model here took 25 s. The transcript and your notes then go to Anthropic or OpenAI, so it is a choice to make knowing who was in the meeting; the summary says under it who wrote it. They run with no tools, in an empty folder, and only read what Minutes gives them. Write Again With, under a summary, has one meeting written by another without changing the setting.

In Preferences, the summary can also be turned off. From the command line, `minutes summarize <meeting folder> [--by local|claude|codex]` writes one.

## Renaming and deleting a meeting

The menu at the top right of a meeting has Rename Meeting…: the new name goes to the meeting list, the transcript's heading and the folder, which keeps its date in front ("202609260930 Theme Picker Review"). It also has Delete Meeting…: after you confirm, its folder goes to the trash, with the recording, the transcript, the summary and the notes, and can be restored from there. Open Meeting Folder shows the files.

## Nothing lost

If Minutes stops while it records (a crash, a logout, a power cut), the raw audio stays in `~/.cache`, and the next start shows a banner to write its transcript or delete it; started in the background, Minutes says so in a notification.

Each track keeps time on its own: when a device stops sending sound (a headset asleep or taken off), the time it missed is filled with silence, so the two sides stay in step, and the window says that your microphone sends nothing.

## Your data

Recordings and transcripts stay on your computer, in folders only your account can read: `~/Documents/Meetings` and the recordings in progress under `~/.cache` are created with mode `700`, since they hold the voices of people who did not choose where they are kept.

The speech models are downloaded from Hugging Face at a fixed revision, and each file is checked against its SHA-256 before it is used; a file that differs is refused and deleted. The summary model and llama.cpp are checked the same way, and llama.cpp's server only listens on this computer, with a key Minutes makes for each summary.

## Alone at your microphone

Minutes tells apart the voices on each side, so that two people sharing your microphone come out as two. When you are alone at it, that can split your own voice in two as you move or as the room's sound mixes in; say so in the config and your side is one person, you:

```toml
alone_at_mic = true
```

## Muting your microphone

The **Mute My Microphone** button (in the window and in the top bar menu) records silence on your side while it is on: the track keeps its length, so the two sides stay in step. What you say while muted stays out of the preview and the transcript.

With Teams, Minutes can follow your mute button there too. Muting yourself in Teams only stops what Teams sends; your microphone still hears you, and so would Minutes. If Teams runs with a debugging port (teams-for-linux started with `--remote-debugging-port`), set it in the config:

```toml
teams_debug_port = 9222
```

Twice a second while recording, Minutes then reads the Teams window: whether you are muted there, your name, who else is in the call, and whose tile Teams lights up as they speak. It only reads the page, never clicks or sends anything, and only when this is set, since that port gives full control of Teams. With it:

- while you are muted in Teams your side is recorded as silence;
- each line of the preview from the other side takes the name of the person Teams showed speaking as it was said;
- in the transcript, each voice found on the other side takes the name Teams showed during most of its lines (three at least, each name once), and your side takes yours;
- whisper is told the names of the people in the call, so it spells them as Teams does.

People sharing one room system show as that one tile: the transcript then tells their voices apart without naming them.

A Bluetooth headset such as AirPods only gives its microphone once an app switches it to its headset profile, as Teams does when a call starts; outside a call Minutes hears nothing from it, and does not switch it itself, since that would bring your music down to phone quality.

## Words to check

After a meeting, Minutes may show "5 words to check" above its transcript. These are the words whisper was unsure of, or wrote several ways: names, tools, acronyms. For each, Check… shows the sentence it is in, plays the moment it was said, and asks what to do:

- **Keep this spelling**, corrected if needed: the transcript is fixed now, a `fix` line catches the wrong spellings from now on, and the word joins the `prompt`, so whisper expects it in the next meetings;
- **Set aside**: an `ignore` line, and the word is not asked about again.

At most 10 words a meeting, close spellings of one word first ("Zabix", "Zabitz"), then the words whisper was least sure of. A word the dictionary does not know but whisper wrote sure of itself (Grafana, Kubernetes) is not asked: on two real meetings, right terms like these came out at 0.94 and above, the mistakes below 0.2. The dictionary comes from hunspell when it is installed (`hunspell-fr` for French); without it, only close spellings are asked about. Words the settings already have, and the names of the people in the call, are not asked either, so the list shrinks meeting after meeting.

## Call detection

While Minutes runs, it looks at the PipeWire graph every three seconds. An app that both takes the microphone and plays sound for ten seconds is in a call: Teams, Meet in a browser, Zoom, without Minutes knowing any of them. A video (sound out only) or a voice memo (microphone only) is not. Minutes then shows a notification with a Record button, and reminds you to tell the others first; it never starts on its own. When the call it records ends, it stops and says so: after about fifteen seconds without the call's sound, or within two seconds of leaving a Teams call when it reads Teams (`teams_debug_port`). While Teams says you are still in the call, a call gone quiet (everyone muted, people waiting to start) is not taken for its end. Each stop Minutes decides on its own is written to the journal with its reason.

## GNOME Shell extension

`extension/` shows in the top bar while Minutes records, is paused or writes a transcript: a red dot and the time, with a menu to pause, stop or open Minutes. It stays hidden the rest of the time. It reads Minutes' state over D-Bus (the `status` action of the app), so it needs nothing but Minutes running.

```bash
extension/build.sh --install                  # then log out and in
gnome-extensions enable minutes@gheop.github
```

## Layout

- `engine/`: recording, transcription, speakers and meeting folders, without GTK, so it runs and is tested without a display. `engine/src/session.rs` is one meeting from Start to transcript.
- `app/`: the GNOME app (GTK 4, libadwaita, translations in `app/po/`).
- `engine/src/calls.rs`: telling a call from the PipeWire graph, tested on graphs in `engine/tests/fixtures/pipewire/`.
- `extension/`: the GNOME Shell extension; `status.js` is what it shows for each state, apart from the Shell so it can be tested.
- `bench/`: transcript quality (`run.py`, with thresholds) and timing (`perf.py`); `PERF.md` has the numbers.

## Testing

```bash
cargo test --workspace --release        # the window test needs a display, and is skipped without one
gjs -m extension/tests/status.test.js   # what the top bar shows
extension/tests/shell-smoke.sh          # loads the extension into a GNOME Shell with no screen
bench/run.py --ami --check              # transcript and speaker quality against the thresholds
bench/write_up.py                       # what happens after Stop, from the raw tracks to the meeting folder
```

The CI builds and tests without GPU support: the CUDA toolkit is about 3 GB to install for a job that would only compile. Build with `--features vulkan` (and `--features cuda`) before a release.

Warnings from the app go to the journal: `journalctl --user -t minutes`.

## Configuration

`~/.config/minutes/config.toml` (moved there from `~/.config/omarchy-meeting-recorder/` at the first start of 0.8.0):

```toml
model = "large-v3-turbo"
prompt = "Budget review with Maya Okafor and Tom Lindqvist: the CAPEX, the SLA, Kubernetes."
fix = "Okafur => Okafor"
```

`model` is `large-v3-turbo` unless set. `large-v3-turbo-q5_0` is the same model in 5 bits, a third of the size (574 MB): on this laptop it made a 42-minute French hearing 6 % faster with the same text, but a 17-minute English meeting 10 % slower, as whisper had to try hard passages again more often; worth it mostly when the GPU is short of memory. `large-v3-turbo-q8_0` (874 MB) lost a passage once in the tests. `tiny` to `large-v3` are the other models whisper.cpp offers.

`engine = "whisper"` keeps whisper where Cohere Transcribe 2 is installed (see above).

`summary = false` turns the summary off, and `summary_by = "claude"` or `"codex"` has it written by Claude Code or Codex (Preferences sets both).

`prompt` tells whisper the names and words to expect, for the whole recording: on a French meeting it took misspelled work terms from 13 to 2 in 74 minutes. A word it still gets wrong needs a `fix` line, which replaces it in the finished transcript. Both stay on your computer, in your config, and grow as you answer the words to check after a meeting. `ignore = "word"` lines are the words set aside there.

## License

MIT, like the project it comes from. See [LICENSE](LICENSE).

## Changelog

### Unreleased — Cohere Transcribe 2

- The Vulkan install builds CrispASR and transcribes with Cohere Transcribe 2 Nano: the transcript of a 74-minute meeting in 113 s instead of 358 s, with as many work terms right; whisper stays for the other installs and languages, and Preferences or `engine = "whisper"` keeps it
- The words of `prompt` and the names in the call are favoured as Cohere decodes
- The preview uses Cohere too: drafts 0.2 to 0.3 s behind the speech instead of 1.6 to 1.7 s
- Cohere also writes the transcript during the call: a 74-minute meeting is ready 56 s after Stop instead of 121 s
- With the Vulkan install, the voices are told apart during the call too: that meeting is ready 4 s after Stop
- A meeting records the model that made its transcript, Cohere's included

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

- The config, the downloaded models and the recordings waiting in the cache move from `omarchy-meeting-recorder` folders to `minutes` ones at the first start; nothing is downloaded again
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

### v0.1.0 — A GNOME app on the engine of omarchy-meeting-recorder (2026-09-26)

- New GNOME interface in GTK 4 and libadwaita: the meetings on the left; getting ready, recording, writing the transcript and reading it on the right
- In English and French
- A GNOME Shell extension shows the recording in the top bar, with pause and stop, and a notification says when the transcript is ready
- GPU transcription on NVIDIA cards with the `cuda` feature
- `prompt` and `fix` in the config for names and words whisper gets wrong
- Speakers are found only where someone speaks: a call is transcribed 15 to 30 % faster, with the same quality
- The whisper model loads while the speakers are found
- Call detection: an app that takes the microphone and plays sound is a call; Minutes offers to record it, and to stop when it ends
- No more "unknown language" warning when nothing was said
