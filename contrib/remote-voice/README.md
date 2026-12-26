# Voice on a remote box, with your Mac's microphone

Use `/voice` in Claude Code or Codex on a Linux box you reach over SSH, with the microphone and speakers of the Mac in front of you. It's for boxes without a sound card.

**This is a stopgap:** scripts to run by hand, apart from taskman itself. They've been used on one Mac (Apple silicon) with one box (Ubuntu 24.04, arm64).

You run everything on the Mac. The scripts reach the box over SSH. Below, `mybox` is whatever you type after `ssh` to get there.

## Who can listen

While it's open, **any program running as your user on the box can use your microphone**, coding agents included, and so can the box's administrators. Open it only for a box you trust, and close it when you're done. It closes by itself after an hour.

## Set up, once

You need a Mac with Apple's command line tools (`xcode-select --install`), and a Debian or Ubuntu box where you can use `sudo`.

```bash
cd contrib/remote-voice
./setup.sh check mybox   # looks at the box, changes nothing
./setup.sh mac           # installs PulseAudio, a sound server, on the Mac
./setup.sh box mybox     # installs sound packages on the box, after listing them
```

If Homebrew is in its standard folder (`/opt/homebrew`, or `/usr/local` on an Intel Mac), PulseAudio is installed with it, after showing what that adds and upgrades. Otherwise, or with `./setup.sh mac separate`, it's compiled in a folder of its own, which took about 15 minutes on our Mac (keep the lid open, as a sleeping Mac stops the build): Homebrew has few ready-made packages for other folders.

## Use it

1. In one Mac window, open the microphone. Speak when it asks, wait for `OPEN:`, and leave the window alone:

   ```bash
   ./setup.sh open
   ```

2. In a second Mac window, get a shell on the box:

   ```bash
   ./setup.sh shell
   ```

3. In that shell, run `claude`, then `/voice` to dictate or `/voice call` for a call (if your account has it).

4. When you're done, press ctrl+c in the first window and check that it says `Closed`.

**Use `./setup.sh shell`, not plain `ssh`.** Only that shell knows where your Mac's sound is. For the same reason, sessions in a taskman that runs as the background service, or that was started from another login, can't use it.

`./setup.sh try` records 5 seconds on the box and plays them back, to check the sound without Claude.

## Codex

Codex's voice stops after a few seconds with Ubuntu 24.04's sound plugin, probably because of [a bug that's fixed upstream but not released yet](https://github.com/alsa-project/alsa-plugins/issues/65). `./setup.sh codex-fix` makes a corrected copy of the plugin for your user on the box and leaves the system's file alone. It works only for the exact version in Ubuntu 24.04 on arm64, and stops on any other. With it, a short Codex chat worked; long ones haven't been tried.

## If something goes wrong

| You see | Do this |
| --- | --- |
| `voice audio devices could not open` (Codex), or Claude finds no microphone | Check that the first window says `OPEN:`, and that you started the shell with `./setup.sh shell`. In it, `echo $PULSE_SERVER` should print a path. If both are right, try again after a few seconds: Codex gives up if the link is slow |
| `voice audio session stopped unexpectedly` (Codex) | See [Codex](#codex) |
| `macOS gives only silence` | In System Settings, Privacy & Security, Microphone, turn on your terminal app |
| `PulseAudio didn't answer` or `ended by itself` | Run `./setup.sh open` again. If it repeats, look in `~/.voice-test/pulseaudio.log` |
| `this is already set up on another box` | It handles one box at a time: `./undo.sh box`, then set up the new one |
| Your headset isn't used | Connect it before you open |

## Remove it

```bash
./undo.sh        # the box, then the Mac
./undo.sh box    # the box only, such as before moving to another one
```

It removes the packages it added, after listing them. On the box, it stops if that would take others along: read apt's list before you say yes. On the Mac, it leaves any that you or another package now use, and it can't take back Homebrew's upgrades of packages you already had. `./undo.sh keep-packages` leaves the packages on both. It doesn't undo the microphone permission you gave your terminal, or Claude's own `/voice` setting on the box (`/voice off`).

## What it changes

- **On the Mac:** the folder `~/.voice-test`, and PulseAudio with what it needs: in your Homebrew, or in that folder with its own copy of Homebrew (about 900 MB).
- **On the box:** the packages it lists (63 on ours), `~/.asoundrc` and `~/.voice-test`. It stops if the box has a sound card of its own, as this would take over its default sound device, if you already have a `~/.asoundrc`, or if installing would change packages that are already there.
- **The link:** PulseAudio listens on the Mac's 127.0.0.1 only, and SSH carries it to a private socket on the box. Every opening makes a new key, and a wrong key is tried from both ends before it says `OPEN:`.
