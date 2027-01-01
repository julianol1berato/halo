<a id="readme-top"></a>

<div align="center">

<img src="assets/halo.svg" width="120" alt="halo logo">

<h1>halo</h1>

<p><b>RGB lighting and fans for the whole PC, on Linux.</b><br>Corsair, NZXT, ASUS Aura, RGB RAM and every OpenRGB device, in one GTK 4 window, in sync.<br>Inspired by <a href="https://gitlab.com/CalcProgrammer1/OpenRGB">OpenRGB</a>, in the look of <a href="https://github.com/elyesghazel/zunder">zunder</a>.</p>

<p>
  <a href="https://github.com/elyesghazel/halo/actions/workflows/ci.yml"><img alt="ci" src="https://img.shields.io/github/actions/workflow/status/elyesghazel/halo/ci.yml?style=flat-square&label=ci&logo=githubactions&logoColor=white"></a>
  <a href="https://github.com/elyesghazel/halo/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/elyesghazel/halo?style=flat-square&logo=github&label=release&color=4c1"></a>
  <a href="https://github.com/elyesghazel/halo/releases"><img alt="downloads" src="https://img.shields.io/github/downloads/elyesghazel/halo/total?style=flat-square&color=blue"></a>
  <a href="https://github.com/elyesghazel/halo/blob/main/LICENSE"><img alt="license" src="https://img.shields.io/github/license/elyesghazel/halo?style=flat-square&color=lightgrey"></a>
  <br>
  <a href="https://www.rust-lang.org"><img alt="rust" src="https://img.shields.io/badge/rust-2024-CE422B?style=flat-square&logo=rust&logoColor=white"></a>
  <a href="https://gtk.org"><img alt="gtk4" src="https://img.shields.io/badge/GTK-4-4A86CF?style=flat-square&logo=gtk&logoColor=white"></a>
  <img alt="platform" src="https://img.shields.io/badge/platform-linux-FCC624?style=flat-square&logo=linux&logoColor=white">
  <img alt="openrgb" src="https://img.shields.io/badge/OpenRGB-SDK-6E40C9?style=flat-square">
  <a href="https://github.com/elyesghazel/halo/stargazers"><img alt="stars" src="https://img.shields.io/github/stars/elyesghazel/halo?style=flat-square&logo=github&color=yellow"></a>
</p>

<p><a href="#install"><b>Install</b></a> · <a href="#features"><b>Features</b></a> · <a href="#supported-devices"><b>Devices</b></a> · <a href="#using-it"><b>Usage</b></a> · <a href="https://github.com/elyesghazel/halo/releases"><b>Releases</b></a></p>

<a href="https://ko-fi.com/elyesghazel"><img alt="Support me on Ko-fi" src="https://ko-fi.com/img/githubbutton_sm.svg"></a>

</div>

---

```sh
curl -fsSL https://raw.githubusercontent.com/elyesghazel/halo/main/get.sh | sh
```

## Features

- **Finds your devices on its own.** No drivers to pick, no config files. Plug in, open halo.
- **One click for access.** The first time, halo asks for your password once to add a udev rule, so you can control the devices without running anything as root.
- **Live picture of your PC.** Every fan, pump ring and strip is drawn with its LEDs, showing exactly what the real ones show.
- **Effects in sync everywhere:** Static, Gradient, Breathing, Rainbow, Spectrum, Wave, Chase, Off. Pick colors, speed and brightness for everything at once, or give any zone its own.
- **Say what's plugged in.** Corsair channels and ARGB headers can't tell how many LEDs hang on them, so you add your fans and strips from a list (LL120, QL120, SP120, HD120, ML PRO, LED strips, generic ARGB fans) or by count. NZXT devices report theirs.
- **Fans and temperatures.** One page with every fan the system sees (Corsair, NZXT, mainboard, GPU), spinning at their real speed, plus CPU, GPU and liquid temperatures. Fans on a Commander PRO and the pump on a Kraken can be set: Silent, Balanced, Performance, Full speed or a fixed percentage, following the CPU, GPU or liquid temperature. They stay on Auto (untouched) until you pick something.
- **Everything else through OpenRGB.** If OpenRGB's SDK server is running, halo picks up every device OpenRGB knows (RAM, GPUs, Gigabyte and MSI boards, keyboards, mice) and runs the same effects on them, in sync. Devices halo drives itself are skipped there, so nothing gets two masters.
- **Runs in the background.** Closing the window keeps the lights going; halo starts with your desktop (GNOME, KDE, Hyprland and anything with XDG autostart).
- **Lights off with the screen.** Switch it on in Settings and the lights go dark while your monitors sleep.
- **Command line** for scripts and keybinds: `halo set static ff0000`, `halo off`, `halo brightness 40`.

## Supported devices

| Brand | Devices |
|---|---|
| Corsair | Commander PRO (LEDs, fan speeds, temperature probes), Lighting Node PRO, Lighting Node CORE, LS100 Lighting Kit, Obsidian 1000D |
| Anything OpenRGB supports | through its SDK server: start OpenRGB, then SDK Server > Start Server (or run `openrgb --server`) |
| NZXT | Kraken X53 / X63 / X73 (pump ring, logo, RGB header, pump speed), Kraken X42 / X52 / X62 / X72 (ring, logo, pump and fan speed; untested), Smart Device V2, RGB & Fan Controller, RGB Controller, HUE 2, HUE 2 Ambient |
| ASUS | Aura mainboards (ROG / TUF / Prime, B450 to X870): the board's LEDs and its ARGB headers |
| Redragon | Keyboards with an EVision / Sonix chip and USB id `0c45:5004`: tested on a K582 (`lsusb` calls it Mitra RGB); Kumara K552, Devarajas K556 and others share the id and protocol. They run the effects themselves (first color only), since they store every change in their memory |
| RGB RAM | Sticks with an ENE controller on the mainboard SMBus: G.Skill Trident Z RGB / Trident Z Neo / Z5 RGB, T-Force Delta, Geil Super Luce and others |

halo talks to them as plain USB HID devices through `/dev/hidraw`, using the protocols OpenRGB and [liquidctl](https://github.com/liquidctl/liquidctl) documented. It works alongside the `corsair-cpro` and `nzxt-kraken3` kernel drivers, so other tools reading those sensors keep working.

RGB RAM sits on the mainboard's SMBus. halo's udev rule opens only the SMBus adapters (never graphics card buses) to the person at the computer, and loads `i2c-dev`. It only writes to controllers that pass OpenRGB's ENE check and report a known firmware. GPUs and other SMBus devices are left to OpenRGB. If you'd like a device supported directly, open an issue with `halo list` and `lsusb` output.

Mainboard fan headers show up when your board's sensor driver is loaded (`nct6775`, `it87`, `asus-ec-sensors`...). halo reads them but leaves their speed to the BIOS.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/elyesghazel/halo/main/get.sh | sh
```

That's all. It downloads halo (no Rust or compiler needed), installs GTK 4 if it's missing, and runs `halo setup`, which asks for your password **once** to:

- add a udev rule (`/etc/udev/rules.d/60-halo.rules`) so the person at the computer may use the supported USB devices and the mainboard's SMBus (for RGB RAM), without running anything as root,
- load `i2c-dev` at boot (`/etc/modules-load.d/halo.conf`), for RGB RAM.

It also adds **Halo** to your app launcher and starts it in the background when you log in. Run the same line again to update; `… | sh -s -- --uninstall` removes it all again (your settings stay).

Works on any x86_64 distro from about 2024 on (Arch, Fedora 40+, Ubuntu 24.04+, Debian 13, openSUSE Tumbleweed). Older or other machines build it from source automatically; `… | sh -s -- --source` forces that.

### Arch (AUR)

```sh
yay -S halo-rgb
```

The package ships the udev rule itself, so there's no password prompt in halo and nothing to set up: open Halo and your devices are there.

<details>
<summary>By hand</summary>

```sh
sudo pacman -S --needed gtk4 rust   # Debian/Ubuntu: libgtk-4-dev, Fedora: gtk4-devel
git clone https://github.com/elyesghazel/halo
cd halo
cargo build --release
install -Dm755 target/release/halo ~/.local/bin/halo
halo setup
```

Packagers: `packaging/` has the udev rule, the modules-load file and the launcher entry; install them to `/usr/lib/udev/rules.d/`, `/usr/lib/modules-load.d/` and `/usr/share/applications/` and halo won't ask for anything. `packaging/aur/PKGBUILD` shows the whole thing.
</details>

### Releases

Push a tag (`git tag v0.2.0 && git push --tags`): GitHub Actions tests, builds and attaches `halo-x86_64-linux.tar.gz` to a release, which the install line picks up.

## Using it

Open **Halo** from your launcher. The first page sets the lighting for every device. Each device has its own page with its zones: add what's plugged into a Corsair channel or ARGB header (in chain order, starting at the controller), or switch on **Own lighting** to give that zone a different effect.

Closing the window keeps halo running so animations keep going and Corsair controllers don't fall back to their stored effect. **Settings > Stop** quits it; fans halo was steering are left at a safe 70% (pumps 80%), since the devices keep the last speed they got.

```text
halo                      open the window (starts halo if it isn't running)
halo --background         start without a window (what login autostart runs)
halo setup                device access, launcher entry and autostart, in one go
halo list                 the devices halo found
halo set <effect> [colors…] [--speed 1-100]
                          static gradient breathing rainbow spectrum wave chase off
halo off                  all LEDs dark
halo brightness <0-100>
halo quit                 stop the running halo
```

If a controller's firmware hangs (the Commander PRO does this when two programs talk to it at once), halo resets it over USB by itself, or with **Settings > Reset now**. If it stays stuck, switch the PC fully off, power supply included, for ten seconds.

Settings live in `~/.config/halo/config.toml`. `theme` takes any zunder palette name (`graphite`, `catppuccin-mocha`, `tokyo-night`, ...) or `zunder` to follow zunder.

`HALO_DEMO=1 halo` runs with pretend devices, to try it without the hardware.

## Support

If halo saves you time, you can [buy me a coffee on Ko-fi](https://ko-fi.com/elyesghazel). Bug reports, ideas and
pull requests are just as welcome: [open an issue](https://github.com/elyesghazel/halo/issues/new).

## Star history

<a href="https://star-history.com/#elyesghazel/halo&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=elyesghazel/halo&type=Date&theme=dark">
    <img alt="Star history chart" src="https://api.star-history.com/svg?repos=elyesghazel/halo&type=Date" width="600">
  </picture>
</a>

## License

GPL-2.0-or-later, like OpenRGB, whose reverse-engineering made this possible. See [LICENSE](LICENSE).

<div align="right"><a href="#readme-top">back to top ↑</a></div>
