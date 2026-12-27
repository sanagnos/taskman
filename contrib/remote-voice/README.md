# Voice on a remote box, with your Mac's microphone

Use `/voice` in Claude Code or Codex on a Linux box you reach over SSH, with the microphone and speakers of the Mac in front of you. It's for boxes without a sound card.

**This is a stopgap:** scripts to run by hand, apart from taskman itself. They've been used on one Mac (Apple silicon) with one box (Ubuntu 24.04, arm64).

## Use it

On the Mac, in this folder:

```bash
./voice.sh mybox
```

`mybox` is whatever you type after `ssh` to get there: a name, `root@203.0.113.7`, or `-i ~/.ssh/key ubuntu@203.0.113.7`.

- **The first time,** it sets up the box and the Mac, asking before it installs anything. For another box later, only that box is set up.
- **Every time,** it opens the microphone. Speak when it asks, wait for `OPEN:`, and leave the window alone.
- **Then work as usual:** in another window, `ssh mybox`, `claude`, and `/voice` to dictate or `/voice call` for a call (if your account has it).
- **When you're done,** press ctrl+c and check that it says `Closed`. It closes by itself after 8 hours (`./voice.sh --hours 1 mybox` for 1), or when the connection drops.

One box can be open at a time. To check the sound without Claude, run `./voice.sh test` in a second window while it's open: it records 5 seconds on the box and plays them back.

## Who can listen

While it's open, **any program running as your user on the box can use your microphone**, coding agents included, and so can the box's administrators. Open it only for a box you trust, and close it when you're done. If `voice.sh` alone is killed, a second process of its own closes everything. After something that kills both, such as `pkill -9 -f voice.sh`, a program on the box that's recording can keep the microphone, with no time limit: run `./voice.sh mybox` or `./voice.sh undo` to be sure it's closed.

## What you need

- **A Mac** with Apple's command line tools (`xcode-select --install`).
- **A Debian or Ubuntu box** where you're root or can use `sudo`. Log in with an SSH key: it connects several times, and would ask for a password each time.

If Homebrew is in its standard folder (`/opt/homebrew`, or `/usr/local` on an Intel Mac), PulseAudio, a sound server, is installed with it, after showing what that adds and upgrades. Otherwise, or with `./voice.sh --separate mybox`, it's compiled in a folder of its own, which took about 15 minutes on our Mac (keep the lid open, as a sleeping Mac stops the build).

## Codex

Codex's voice stops after a few seconds with Ubuntu 24.04's sound plugin, probably because of [a bug that's fixed upstream but not released yet](https://github.com/alsa-project/alsa-plugins/issues/65). So on Ubuntu 24.04 on arm64, the setup makes a corrected copy of the plugin, one byte changed, which your user's programs on the box then use. The system's own file stays as it is. A short Codex chat worked with it; long ones haven't been tried.

The fix is for that exact version of the plugin. On any other box the setup leaves it out and says so: Codex's voice may stop there.

## Remove it

For every box, then the Mac:

```bash
./voice.sh undo
```

For one box only:

```bash
./voice.sh undo mybox
```

It removes the packages it added, after listing them. It leaves any that you've asked apt or Homebrew for yourself since, except the ones it asks for itself, where it can't tell: `pulseaudio-utils`, `alsa-utils`, `sox`, `libsox-fmt-pulse` and `libasound2-plugins` on the box, and `pulseaudio` on the Mac. On the box, it stops if that would take others along: read apt's list before you say yes. On the Mac, it also leaves any that another package now needs, and it can't take back Homebrew's upgrades of packages you already had. `./voice.sh undo --keep-packages` leaves the packages on both, and `./voice.sh undo --forget mybox` is for a box that's gone.

It doesn't undo the microphone permission you gave your terminal, or Claude's own `/voice` setting on the box (`/voice off`).

## If something goes wrong

| You see | Do this |
| --- | --- |
| `voice audio devices could not open` (Codex), or Claude finds no microphone | Check that the first window says `OPEN:`, then run `./voice.sh test`. If that works, try again after a few seconds: Codex gives up if the link is slow |
| `voice audio session stopped unexpectedly` (Codex) | See [Codex](#codex) |
| `macOS gives only silence` | In System Settings, Privacy & Security, Microphone, turn on your terminal app |
| `PulseAudio didn't answer` or `ended by itself` | Run it again. If it repeats, look in `~/.voice-test/pulseaudio.log` |
| `the box can't reach the Mac's sound server` | If ssh said that forwarding failed, the box's SSH server doesn't allow it (`AllowStreamLocalForwarding`, `DisableForwarding`) |
| `NOT CLOSED` | End what it lists, as it says |
| Your headset isn't used | Connect it before you open |

## What it changes

- **On the Mac:** the folder `~/.voice-test`, and PulseAudio with what it needs: in your Homebrew, or in that folder with its own copy of Homebrew (about 900 MB).
- **On the box:** the packages it lists (63 on ours), `~/.voice-test`, and two settings files that send the box's sound to the Mac: `~/.asoundrc` and `~/.config/pulse/client.conf`. It stops if the box has a sound card of its own, if you already have either file, or if installing would change packages that are already there.
- **The link:** PulseAudio listens on a private socket in `~/.voice-test`, not on a network port, and SSH carries it to a private socket on the box. Every opening makes a new key, and a wrong key is tried from both ends before it says `OPEN:`.

`voice.sh` is the only script to run. `mac/` holds its parts for the Mac, and `box/` what it sends to the box.
