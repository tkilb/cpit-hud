# cpit-hud

Lightweight Wayland/Hyprland HUD-state companion for [CPit](../cpit).

Turns in-game toggle/cycle controls (like Nuclear Option's `IR Flares` / `Radar ECM` countermeasure toggle) into deterministic discrete HOTAS switches:

1. Press & hold your **Flares** or **Jammer** throttle button (mapped to `signal:cm_flares` / `signal:cm_jammer` in your CPit profile).
2. `cpit-hud` receives the edge-triggered `signal` over `cpit.sock`, grabs a single tiny crop of the HUD label strip via `grim` (~5–15 ms), and matches its green-channel binary mask against your saved `.ppm` templates (< 1 ms).
3. If the wrong countermeasure is selected, it sends `Tap key:KEY_V` through CPit, verifies the switch, and holds `key:KEY_X` for as long as you hold your throttle button.

Zero continuous polling, zero game injection, and zero impact on CPit's hot path.

## Build & Install

Build the release binary into `~/bin/cpit-hud` and seed `~/.config/cpit-hud/` with sample configs (preserving any existing files):

```bash
make install
```

## Quick Setup (Nuclear Option)

1. Install the binary and seed `~/.config/cpit-hud/nuclear-option.yaml`:
   ```bash
   make install
   ```
2. Capture your two CM label templates while sitting on the runway (adjust `--region` if your resolution differs from `3840x1600`):
   ```bash
   cpit-hud capture --delay-ms 3000 --region 3290,100,180,40 --out ~/.config/cpit-hud/templates/ir_flares.ppm
   # Press V in-game to switch to Radar ECM, then:
   cpit-hud capture --delay-ms 3000 --region 3290,100,180,40 --out ~/.config/cpit-hud/templates/radar_ecm.ppm
   ```
3. Verify live detection:
   ```bash
   cpit-hud test --delay-ms 3000 --config ~/.config/cpit-hud/nuclear-option.yaml
   ```
4. Bind two throttle buttons in `~/.config/cpit/profiles/nuclear-option.yaml`:
   ```yaml
   - name: Deploy Flares
     from: orion2.t2_up
     to: signal:cm_flares

   - name: Deploy Radar ECM
     from: orion2.t2_down
     to: signal:cm_jammer
   ```
5. Run the companion:
   ```bash
   cpit-hud run --config ~/.config/cpit-hud/nuclear-option.yaml
   ```

## Multiple Discrete HUD Switches (`state_syncs:`)

Alongside the top-level discrete state-sync fields, you can define any number of independent named groups under `state_syncs:` (for example, syncing a 2-position physical landing gear switch against a single in-game toggle key):

```yaml
state_syncs:
  landing_gear:
    region: { x: 200, y: 300, w: 80, h: 28 }
    cycle_key: key:KEY_G
    max_cycles: 1
    states:
      gear_down: templates/gear_down.ppm
    absent_state: gear_up   # optional: assumed when no template matches
    signals:
      gear_down: { want_state: gear_down, deploy_on_hold: false }
      gear_up:   { want_state: gear_up,   deploy_on_hold: false }
```

## Closed-Loop HUD Axis Hold (`axis_holds:`)

`cpit-hud` also includes a generic closed-loop HUD numeric controller (e.g. a sea-skimmer altitude hold) that reads any numeric HUD region (`value_region`, plus an optional `rate_region` for direct 0.1 m/s VSI feedback) and drives an additive, deadman-TTL `AxisOffset` in CPit while your physical stick remains live for temporary override.

1. Capture a few screenshots of the numeric HUD region(s) and slice them into glyph templates (`0.ppm`–`9.ppm`, plus optional `minus.ppm` and `dot.ppm`):
   ```bash
   cpit-hud capture --delay-ms 3000 --region 2400,780,110,36 --out /tmp/alt.ppm
   cpit-hud extract-glyphs --in /tmp/alt.ppm --out-dir ~/.config/cpit-hud/templates/digits --labels 045
   ```
2. Uncomment and adjust the `axis_holds:` block in `~/.config/cpit-hud/nuclear-option.yaml`, bind your throttle switch to `signal:sea_skimmer` in your CPit profile, and verify live digit parsing without sending inputs:
   ```bash
   cpit-hud test --delay-ms 3000 --config ~/.config/cpit-hud/nuclear-option.yaml
   ```
