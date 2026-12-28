# Pool Controller Integration

> **Status: the adapter is connected and phase 1 (listening) is done: the controller speaks
> the expected protocol. Phase 2 decodes a recording of it correctly but has not run on the
> Pi. Phases 3 and 4 (the light, pool/spa switching) are written and tested against a
> simulated controller. Both lights work on the real panel (2026-12-27); pool/spa switching
> has not been tried on it. They are off unless
> `POOL_CONTROLLER_READ_ONLY=false`. The thermostat, "spa ready by", alerts, history, lights
> and virtual remote are written and tested the same way. The thermostat is off by
> default, and when enabled it only logs until `THERMOSTAT_DRY_RUN=false`.**
> Updated 2026-12-27 from photos of the main unit and the Pi's box. Items marked
> **[confirm]** need a photo or an answer before the step that depends on them.

## Summary

- The main unit is sold as Blue Haven "SmartControl Automation". Its board is Goldline (now
  Hayward), `007-266-01`, and its layout and `AQL-TW-RF-PS-8` remote match an **Aqua Logic
  PS-8**. The listening test confirmed that it speaks the same protocol.
- The protocol does not need reverse engineering. Hayward published its framing, and the
  MIT-licensed [`swilson/aqualogic`](https://github.com/swilson/aqualogic) library decodes
  the bus itself. We port the parts we need to Rust.
- The Pi joins the bus as another remote keypad: it reads the display and LEDs, and
  presses buttons. The Aqua Logic stays in charge of its valves, relays and interlocks.
- **The Pi is the thermostat.** It already switches the heater; the bus gives it the water
  temperature it needs to do that by target instead of by hand.
- We start by only listening, then press a harmless button (the light), then move valves.

## What the bus gives us

| Goal | How | Limits |
|---|---|---|
| Switch pool / spa | Press `POOL_SPA`, confirm with the Pool, Spa and Spillover LEDs | It is a cycling button, not "set to spa" |
| Read temperature | Parse `Pool Temp`, `Spa Temp` and `Air Temp` from the display text | One water sensor, so only the active body is measured |
| Heater | The Pi switches it through its own relay, using the bus temperature | The Aqua Logic's heater functions are not used; its Heater1 LED says nothing about this heater |
| Filter pump | Read the Filter LED; press `FILTER` | Speed stays on the Pi's four GPIO lines; the pump is a Pentair and can't use the Aqua Logic's bus |

The water sensor is clamped into the pipe between the pump and the filter, so it is before
the heater (photo, 2026-12-26). It reads the pool or the spa depending on the suction valve, and only
represents that body while water is flowing.

## Connecting it

### Safety

The remote terminals are low voltage, but they are in the same enclosure as 120/240 V
breakers and relays.

- Turn off the breaker **at the house panel** that feeds the Aqua Logic. Its own breakers
  leave the incoming lugs live.
- Check with a meter or voltage tester before reaching in.
- If anything inside doesn't match this document, stop and take a photo.

### Terminals

The green 4-screw block at the top left of the board, marked **REMOTE DISPLAY**, is for
wired remotes. It is empty, so nothing needs to be shared or moved.

| Terminal | Board label | Signal | Adapter terminal | Suggested Cat3/Cat5e wire |
|---|---|---|---|---|
| 1 | RED | +10 V | **Nothing.** It can destroy the adapter | None |
| 2 | BLK | RS-485 A | `TXD+ (A+)` | Orange |
| 3 | YEL | RS-485 B | `TXD- (B-)` | White/orange |
| 4 | GRN | Signal ground | `GND` | Blue and white/blue together |

GRN is not the bare earth bar at the bottom of the enclosure; never join the two.

Leave the adapter's `3V3`, `RXD+` and `RXD-` terminals empty. `3V3` is an output, and the
`RXD` pair is only for RS-422.

The A and B assignment comes from the library's wiki; the manual confirms that 1 and 4 are
power and 2 and 3 are data. Some adapters label A and B the other way round. If we see only
garbage, swapping them is the first thing to try.

- Up to three wired remotes are allowed, on up to 500 ft of cable, with at most two wires
  per terminal.
- The wireless antenna uses its own connector. Leave that alone.
- A new outdoor-rated cable has to be run. Lay it loosely and pass the phase 1 test before
  fixing it in place. Follow the low-voltage sensor cables down the left side, never share
  a conduit or opening with mains wiring, and enter the Pi's box from below.
- Mount the adapter in the Pi's box, away from the relays, on a free USB port.
- Prefer twisted pair for A/B. Don't add a termination resistor unless we see errors.

### The adapter

DSD TECH SH-U11F, an isolated USB to RS-485/RS-422 converter with an FTDI FT232RNL chip.
It suits this job:

- **USB**, so it uses no GPIO pins. A UART board would have needed BCM 14, the sump's high
  float switch.
- **Isolated**, which keeps the outdoor wiring electrically separate from the Pi.
- **FTDI**, whose receive delay Linux can lower from 16 ms to 1 ms. That helps with the
  timing risk below, but doesn't remove it.

Leave both 120 ohm jumpers (`120R`) off to start; check whether they came fitted. We
expect the adapter to switch between sending and receiving by itself, which the first
transmit test will confirm.

### The wireless remote

"The base receiver is not responding" comes from a spotty wireless link. The Pi's
connection is wired and doesn't use the base receiver, so it isn't affected.

### Still needed from the site

1. The pump's manufacture date, from its label.
2. The Aqua Logic's software revision (Diagnostics menu).

## Protocol

RS-485 half duplex, **19200 baud, 8 data bits, no parity, 2 stop bits**.

```
10 02 | type (2) | payload | checksum (2, big-endian) | 10 03
```

- The checksum is the sum of every byte from `10 02` to the end of the payload.
- A `10` inside the type, payload or checksum is followed by an inserted `00`.

| Type | Direction | Meaning |
|---|---|---|
| `01 01` | from controller | Keep-alive; also "any keys pressed?", about every 100 ms |
| `01 02` | from controller | LEDs: 4 bytes on, 4 bytes blinking, little-endian |
| `01 03` | from controller | Display text |
| `00 02` / `00 03` | to controller | Key press from local / remote wired panel |
| `00 83` | to controller | Key press from wireless remote; needed for `HEATER_1` |
| `04 0a` | from controller | LEDs and display text together; ignored, as it repeats the two above |
| `0c 01` / `00 0c` | pump bus | Speed request / status, Hayward variable-speed pumps only |

Display text is 40 characters, two lines of 20. The top bit of a character makes it blink
(the clock's colon is `ba`), and the degree sign is `5f`.

**What the real controller sends** (55 seconds, pool mode, 2026-12-26; kept as a test in
`src/hydro/pool_controller/testdata/`): every checksum was valid. LEDs repeat about every 2
seconds. The display cycles about every 16 seconds through the clock, pool temperature, air
temperature and "Heat Pump / Manual Off". A few other types (`04 07`, `04 a0`, `04 ae`,
`00 04`) appear rarely; we don't know them and ignore them.

Spa mode, recorded the same day, reads just as cleanly: Spa and Filter LEDs, `Spa Temp`, and a
"Spa-CountDn" page. Spa mode has a 6-hour limit (confirmed by the owner 2026-12-27), which this
page counts down. We expect the controller to return to pool mode when it ends **[confirm]**;
the thermostat would then use the pool target. The manuals don't describe this countdown.

**We send keys as a wireless remote (`00 83`), not as the main unit's panel (`00 02`).**
Service mode is how a technician locks out remote keypads while working. The Python library
sends `00 02`, which may bypass that lockout. As a second layer, we refuse to transmit
whenever the Service LED is on.

We first sent `00 03`, a wired remote, with 2-byte codes. On 2026-12-27 the port sent 122
bytes, about ten presses over two light requests, and the panel didn't react. The
[ESPHome component](https://github.com/arjeousski/esphome_aqualogic) sends 4-byte codes in
wired frames by default and calls 2-byte codes a legacy format, so ours were probably the
wrong size. The wireless format is recorded working here (below), and
presses sent with it registered the same day.

The recordings include presses of the owner's wireless remote. Its pool/spa press was
`00 83` with payload `01 40 00 00 00 40 00 00 00 00`, which confirms the `POOL_SPA` code
(`40`). The panel's LEDs changed within 0.1 s, and one frame was enough. It also sends a
frame with no key about every 20 seconds, probably to say it is there.

Test vectors, computed from those rules:

| Frame | Bytes |
|---|---|
| Keep-alive | `10 02 01 01 00 14 10 03` |
| `LIGHTS` | `10 02 00 83 01 00 01 00 00 00 01 00 00 00 00 98 10 03` |
| `POOL_SPA` | `10 02 00 83 01 40 00 00 00 40 00 00 00 00 01 16 10 03` |
| `FILTER` | `10 02 00 83 01 80 00 00 00 80 00 00 00 00 01 96 10 03` |
| `MINUS` (has escapes) | `10 02 00 83 01 10 00 00 00 00 10 00 00 00 00 00 00 b6 10 03` |
| `HEATER_1` | `10 02 00 83 01 00 00 04 00 00 00 04 00 00 00 9e 10 03` |

**Timing is the main technical risk.** The controller is the bus master, and a real remote
answers within 1 ms of the keep-alive. Linux can't guarantee that, so some presses will
be lost. We reduce this with a dedicated thread, a low-latency USB setting where the chip
supports it (FTDI defaults to 16 ms), and confirmation by LED. If it is still unreliable,
the fallback is a microcontroller, or Hayward's `AQ-CO-SERIAL` module, which handles the
timing itself but requires software revision 2.2 or later.

## Software design

```
AquaLogic ──RS-485── adapter ── bus thread ──► watch<PoolState> ──► API, thermostat, alerts
                                    ▲
                                    └──────── mpsc<KeyPress> ◄───── mode controller
```

```
src/hydro/pool_controller/
  frame.rs    byte stream <-> frames; pure, no I/O
  state.rs    LED bits and display text -> PoolState; pure
  link.rs     SerialLink trait and its rppal::uart::Uart version
  keys.rs     the keys we may press, and their frames
  bus.rs      thread: read and publish state, send a key after a keep-alive
  status.rs   the GET /pool/status response
    control.rs  lights, filter, menu keys and pool/spa switching
  mode_watch.rs  heater off after any mode change; filter back on after the spa limit
src/hydro/thermostat.rs    heat decision, no I/O
src/hydro/pool_heat.rs     holds the targets; applies the decisions to the relay
src/hydro/pool_ready.rs    "spa ready by"
src/hydro/pool_history.rs  a sample a minute; chart data; the spa's heating rate
src/hydro/pool_alerts.rs   alerts and freeze watch
src/hydro/pool_system.rs   starts all of these
```

- **No new dependency.** `rppal`, already in use, supports USB serial ports through
  `Uart::with_path`.
- **A dedicated OS thread** does the blocking reads. An async task would add delay in the
  one place it matters.
- **Never hold the `Hydro` mutex during a mode change.** Every hardware route shares that
  lock, and valves can take a minute. Handlers clone a handle and return `202`.
- **Every reading has a timestamp.** Temperatures also record which body they describe.
  Old readings are reported as stale, never as current.
- **Serial failure must not stop the app.** The sump is flood protection. A missing or
  unplugged adapter logs an error and retries; it never panics.

- **Only allow-listed keys can be sent.** `SERVICE` / `SYSTEM_OFF` is never one of them:
  System Off also overrides freeze protection.
- **The Aqua Logic's own timers still run.** They can undo a manual change at the next
  programmed time, so the app shows what the bus reports, not what we last asked for.

### Configuration

| Variable | Default | Meaning |
|---|---|---|
| `POOL_CONTROLLER_ENABLED` | `false` | Off means today's behaviour exactly |
| `POOL_CONTROLLER_PORT` | none | Use a stable `/dev/serial/by-id/...` path |
| `POOL_CONTROLLER_READ_ONLY` | `true` | Listen, but never transmit. Only `false` turns on the controls |
| `POOL_CONTROLLER_STALE_SECS` | `10` | Bus silence before state counts as stale |
| `POOL_ALERT_EMAILS` | `true` | Email alerts to `MAILER_ERROR_CONTACT`. They always show in the app |
| `THERMOSTAT_ENABLED` | `false` | Off means `/heater` works exactly as today |
| `THERMOSTAT_DRY_RUN` | `true` | Log decisions and leave the relay to `/heater`. Only `false` lets the thermostat heat |
| `THERMOSTAT_SPEEDS` | none | Pump speeds that give the heater enough flow; none listed means no heating. Here: `low,med,max`, adding `high` once its fault is fixed |
| `THERMOSTAT_MAX_POOL_F` / `_MAX_SPA_F` | `90` / `104` | Highest target accepted. Until the heater's `StoP` is raised, a spa target above 102 °F stops at about 102 °F |
| `THERMOSTAT_MIN_AIR_F` | `50` | No heating below this air temperature |

If any `THERMOSTAT_*` value can't be read, the thermostat stays off, because a default could be
hotter than what was meant.

The `rpsump` service user also needs access to the port, usually through the `dialout`
group.

### API

| Route | Purpose |
|---|---|
| `GET /pool/status` | Mode, temperatures with age, LEDs, display text, bus health. Mode and LEDs are `null` when the bus is stale. `canControl` says whether the routes below work; `spaMinutesLeft` is the time until the spa's limit; `modeChange` follows a switch (`selecting`, `valvesTurning`, `restoringFilter`, `done`, `failed`) |
| `POST /pool/mode` | `{"mode": "pool" \| "spa"}`; `202` when started, `200` if already there. Spillover isn't offered: it is not enabled here, and looking for a missing mode would cycle the valves |
| `POST /pool/equipment` | `{"name": "spaLight" \| "poolLight" \| "filter", "on": true}`; `200` once the LED confirms it. The pool light is the panel's Lights, the spa light its Aux1 |
| `POST /pool/key` | `{"key": "menu" \| "left" \| "right" \| "plus" \| "minus"}`; `200` once sent. Never repeated automatically: only the display shows whether it worked. `plus` and `minus` are refused in the Configuration menu |
| `POST /pool/heat` | `{"enabled": true, "poolF": 84, "spaF": 100}`; `400` if a target is over its limit |
| `POST /pool/ready`, `DELETE /pool/ready` | `{"at": "2027-01-01T00:00:00Z", "spaF": 101}`; plans a warm spa, or cancels it |
| `GET /pool/history?hours=24` | Up to 240 points of temperatures, mode, and heater and pump use; at most 31 days |

`/pool/status` also has `alerts`, `heat` (targets, and why heating is off), `canPlan` and
`ready`.

`POST /pool/mode`, `/pool/equipment` and `/pool/key` return `409` when the change isn't possible now
(read-only, another change running, Service mode, valves still turning) and `503` when the
controller doesn't answer.

`/pool_pump` and `/info` keep their current request and response formats. So does `/heater`,
with one change when the thermostat is enabled: `off` still works at once and also disables
heating, but `on` returns `409`, because it would bypass every check below.

### Switching pool and spa

`POOL_SPA` cycles pool → spa → spillover (if enabled) → pool, so a blind retry could
overshoot.

Spillover draws from the pool and returns to the spa, so the spa overflows into the pool. It
is off by default in the Aqua Logic, and appears to be off here: in the recording, one press went straight
from spa to pool, with no spillover in between. The code still copes if it is ever enabled.

**The filter keeps its state across a switch.** If it was on before, it must be on after.
The Aqua Logic, as configured, leaves it off when going from spa to pool, so we turn it back
on ourselves. This covers switches made through the Pi and the end of the spa's 6-hour limit.
After a switch at the panel or remote the filter is left alone: someone may want it off.

**Any mode change turns the heater off,** whoever made it, and keeps it off until the valves
have finished. It is not turned back on. This works in read-only mode too, since the relay is
ours. Otherwise the end of the spa limit would leave the heater running on the pool.

A change from spa to pool counts as the limit running out when the countdown had 2 minutes or
less left. If the controller does something else at the end, such as staying in spa mode with
the filter off, nothing here reacts to it. Watch one countdown finish to be sure.

1. Require fresh state with Service and System Off both unlit. If already in the target
   mode, finish. Remember whether the Filter LED is on.
   Refuse for 45 seconds after any mode change, also after the first contact following a
   restart: the filter may be off only because the valves are still turning.
2. Stop heating: open the relay, and refuse to close it until the switch ends (`409` from
   `/heater`). Until the thermostat exists, the heater is **not** turned back on.
3. Leave the pump's speed line alone. The Aqua Logic cuts pump power while valves turn.
4. Press once and wait for the LEDs to change. If they don't, re-read the state before
   deciding whether to press again. Give up after a few tries and report an error.
5. Wait for the valves to finish turning. The Aqua Logic holds the filter off meanwhile so the
   servos can rotate fully; the display shows "Filter Off 35sec" and the Filter LED goes out
   (recorded 2026-12-26). Never press `FILTER` during this wait. The LEDs show the selected
   mode, not valve position, so allow the full time plus a margin:
   45 seconds, or 10 more than the display says if that is longer.
6. If the filter was on in step 1 and is still off, press `FILTER` once and confirm by its LED.
   It is a toggle, so re-read the LED before any retry. If it was off, leave it off.
7. Wait for priming to finish. Leave the heater off until there is a fresh temperature.

Steps 1 to 6 are built. If the mode changes elsewhere, Service mode starts, or contact is
lost, the switch stops without pressing anything more and says so; the filter may then be
off. Step 7 is the thermostat's flow rule.

Phase 4 confirms step 3 by watching that the pump stops before the valves move.

## Heater: the Pi is the thermostat

Today `POST /heater` closes a relay and leaves it closed until told otherwise, with no check
on flow, temperature or valve position.

**The heater** is a Heat Siphon digital heat pump. The Pi's relay (BCM 10) opens and closes
its 2-wire external control ("EC") input. The Aqua Logic's HEATER 1 and 2 terminals look
unused in the photos, so nothing else can call for heat.

**Decision: the Pi decides when to heat.** You set a target for the pool and one for the spa.
The Pi reads the temperature from the bus and switches the relay to hold the target for
whichever body is active. Using the Aqua Logic as the thermostat was the earlier plan. It
would mean rewiring the heater to HEATER 1, it can't see the Pi's pump speed, and its targets
can only be changed by stepping through menus.

### When it heats

`pool_heat` applies the decision every 5 seconds. If that task ever stops, the relay opens.

The relay closes when the water is 1 °F or more below the target, and opens at the target.
In between, it stays as it is. It may be closed only while **all** of these are true:

- Heating is enabled, and the target is within its limit. No setting can go above 104 °F.
- The bus is not stale, the LEDs were reported in the last minute, and the Service and System Off LEDs are unlit.
- The mode is pool or spa. No heating in spillover. Phase 4 adds a hold during a mode change
  started by the Pi; one made at the panel is covered by the flow rule below.
- The Filter LED is on, not blinking, *and* the Pi's speed is one of `THERMOSTAT_SPEEDS`. It
  is a list, not a minimum, so that a faulty speed such as `high` can be left out.
- Water has been flowing for 3 minutes since the pump started or the mode changed, and the
  temperature was received after that and in the last 5 minutes. Until then it may describe
  water left in the pipe.
- The temperature is plausible: 33 to 110 °F.
- The air was reported in the last 5 minutes and is at least `THERMOSTAT_MIN_AIR_F`, with 2 °F of margin before heating resumes.

If any of these stops being true, the relay opens at once. After opening, it stays open for
at least 5 minutes. After closing, it stays closed for at least 5 minutes even if the water
reaches the target, because a reading that flickers between two degrees otherwise calls for
heat for seconds at a time (seen 2026-12-27). That minimum never carries heating to 1 °F
past the target or to a limit, so a target set at its limit can still give short runs.
`/pool/status` always gives the reason heating is off or waiting.

Heating starts disabled after a restart, in line with the pump speed, which is also cleared.

### What the Heat Siphon does itself

The label says ZL575HP: 117,400 BTU/hr, 50 A maximum breaker, 42.2 A minimum circuit
ampacity. The 50 A breaker fitted matches.

From its manuals. On this unit, EC mode is on and `StoP` is 102 °F (checked 2026-12-25):

| Behaviour | Effect on the design |
|---|---|
| In EC mode it still stops at its own maximum, shown after `StoP` | The owner wants spa targets up to 104 °F, so for now this limit, not the Pi, ends heating at about 102 °F while the Pi keeps calling for heat. `/pool/status` should say "at the heater's own limit" rather than look stuck. If `StoP` is raised to 104 °F, the two limits coincide and it is no longer a higher backup |
| Waits 4 to 5 minutes before restarting | Show "waiting"; a closed relay doesn't mean heat yet |
| Needs 25 to 30 GPM | Sets `THERMOSTAT_SPEEDS` |
| Needs air above 45 to 50 °F; shuts down below about 42 °F | Sets `THERMOSTAT_MIN_AIR_F` |
| Can be switched off at its keypad, ignoring the relay | The Pi can't detect this. Warn if the water doesn't warm after an hour of calling for heat, except when it is already near `StoP` |

We found no required pump cooldown after heating, so the design has none.

### If the sensor is after the heater

**Not the case here: it is before the heater.** Kept in case the plumbing changes.

The reading would then include the heat just added, and heating would stop early. Move the
probe upstream of the heater. To check: with the pump running and heater off, note the
controller's and the Heat Siphon's water temperatures, then heat for 10 minutes in pool mode.
If the controller's rises and the Heat Siphon's doesn't, the probe is after the heater.

### If something fails

- **One owner.** Only the thermostat task switches the heater relay once it is enabled, so
  a request and the control loop can't disagree.
- **rpsump stops or crashes:** the systemd unit drives the heater pin low when the service
  ends (`ExecStopPost`), because a pin can otherwise keep its last level.
- **rpsump hangs:** a systemd watchdog restarts it. The control loop, not just the web
  server, must be what reports healthy.
- **The Pi itself hangs:** its hardware watchdog reboots it.
- **The relay sticks closed:** only the Heat Siphon's own maximum and safety switches can
  stop it. They must stay connected and working.

The watchdogs must not make the sump less reliable, so they are tested against it too.

## Pump: two controls in series

The Aqua Logic controls its power through the Filter
relay; the Pi controls its speed, with the pump in External Control Only mode.

| Filter (Aqua Logic) | Speed (Pi) | Pump |
|---|---|---|
| Off | Any | Not running, though the app reports the speed today |
| On | Off | Powered, not moving |
| On | Low to Max | Running |

- `/pool/status` reports the pump as running only when both are on. `/info` keeps reporting
  the selected speed, so existing clients don't break.
- Setting a speed while Filter is off should offer to turn Filter on, rather than silently
  doing nothing.
- The Aqua Logic's freeze protection turns on Filter, but the pump moves only if the Pi has
  a speed selected. **Below 38 °F the Pi must select one,** and should do so whenever Filter
  turns on by itself. Until this is built, don't leave the speed "off" in freezing weather.
- **Restarting rpsump clears the speed.** Startup drives every pin low and nothing restores
  the last speed, so set one by hand after a deploy, crash or power cut. Saving and
  restoring it automatically was considered and declined.

### The pump: Sta-Rite SuperMax VS

Confirmed by the owner 2026-12-27. Sta-Rite is a Pentair brand, and the pump shares its manual
with the SuperFlo VS and VST. `low` is its Speed 1, 1380 RPM, and
is the lowest speed at which the heater runs without a flow error (tested in
pool mode 2026-12-26; the owner expects the same in spa mode). A
clogged filter lowers the flow at that speed, so the heater's own protection stays the backup.
That may be weak: Heat Siphon says some models sense water pressure, not flow. Its
high-pressure (`Hi P`) trip also reacts to low flow.

`med` is 1700 RPM or more (owner, 2026-12-27), which the pump's published curve puts at about
30 GPM or more. That is an estimate for typical plumbing, not a measurement. The heater also
ran on `med` for about 3 hours in spa mode that day without locking out.

Keep the four GPIO speed lines. The Aqua Logic itself only does 1-speed or 2-speed pumps
through relays. Pentair allows the pump's power to be on a 2-pole relay, so being on the
Filter relay is a supported setup. From its manual:

- **"Off" means off.** External Control Only is on, so the pump's own schedule is disabled.
- **Every start from a stop runs priming**, by default 3450 RPM for 5 minutes, except in
  Quick Clean. Each pool/spa change that stops the pump triggers this. Priming speed can
  be lowered at the keypad, but must still reliably prime the pump.
- **The Pi can't set RPM or read anything back.** Each input selects a speed programmed at
  the keypad. Priority is Quick Clean, then Speed 3, 2, 1, so `max` is presumably Quick
  Clean. **[confirm]**
- **The Start/Stop LED must be lit.** If someone stops the pump at the keypad, it ignores
  the Pi until Start/Stop is pressed again, and the app can't tell.
- **Inputs need 5 to 30 V, but the Pi's 3.3 V pins are wired straight to them.** That is
  below spec, even though most speeds work. Fix: a 4-channel relay board that switches the
  pump's own 5 V output (red wire) to its inputs, set to trigger on a high signal. Never
  join that red wire to the Pi's 5 V supply.
- **RS-485 depends on the pump's age.** Pentair supports it for SuperFlo VST and SuperMax
  VS pumps made after 10/15/20, so the date on the label decides. If it is newer, RS-485 control is
  possible, but on its own adapter: never join it to the Aqua Logic's bus.

**Known fault: `high` acts like "off".** BCM 20 was held high for 12 seconds and read back
correctly, so the Pi's output works. The cause is after the pin: the IO20 screw, the cable,
or the pump's Speed 3 input or saved RPM. Swapping the IO20 and IO21 wires will show which
side it is on. Until it is fixed, never treat `high` as giving flow.

**Existing code issue.** The comment on `PoolPump::on` says the new speed line is raised
before the old one drops, to avoid a moment of "off". The code does the reverse:
`turn_off_all` runs first. Whether the pump notices so short a gap is untested, but it
could stop and then run its priming cycle. Fix the order to match the comment.

## Extras

1 to 5 and 7 are built (2026-12-27), but have not run on the Pi.

**"Spa ready by"** needs `POOL_CONTROLLER_READ_ONLY=false` and `THERMOSTAT_DRY_RUN=false`. It
selects the first of `THERMOSTAT_SPEEDS` if the pump is too slow, switches to spa, turns the
filter on and sets the target.

- The start time uses the median rate of the last 5 heating sessions of 20 minutes or more, or
  10 °F per hour before there are any, plus 15% and 10 minutes.
- It starts at most 5 hours ahead, because spa mode ends after 6. If that is too short, the app
  shows the later time.
- When spa mode ends, heating goes back to how it was, so the pool isn't heated by accident.
- If the switch fails 3 times it gives up and says so. A restart forgets the plan.

**Alerts** are emailed once per occurrence, and again only if the problem returned after 10
quiet minutes:

| Alert | When | For at least |
|---|---|---|
| Check System | Its LED is lit | 1 minute |
| Controller silent | No frames | 5 minutes |
| No flow | Filter on, but the pump speed is off or `high` | 10 minutes |
| Freezing | Air at 38 °F or less and no water moving | 5 minutes |
| Freeze forecast | Forecast low of 34 °F or less, within `WEATHER_FORECAST_HOURS`, and no speed selected | 5 minutes |

"No flow" is worked out from the two controls: nothing here measures flow. The freeze alerts
only warn. Selecting a speed automatically is phase 5 and is **not built**.

**History** keeps one row a minute for 400 days, about 50 MB.

The original list:

1. **Virtual remote.** Mirror the two-line display and LEDs in the web app, with buttons.
   Little extra work, and it avoids the spotty wireless remote.
2. **Alerts.** Email on "Check System", no flow, or a silent bus, using the
   existing mailer.
3. **"Spa ready by 7 pm."** Learn the heating rate from history and start on time.
4. **History.** Store temperature, mode, heater and pump runtime in SQLite for charts.
5. **Pool light and spa light.** Your remote labels these Lights and Aux1. There is no blower.
6. **Chlorinator.** The salt cell runs from its own controller, separate from the Aqua Logic,
   so the bus tells us nothing about it. Investigate integrating it after this project: its
   make and model, any serial port or relay input, and how it detects flow.
7. **Freeze watch.** Combine the air sensor with the existing weather client to warn early.
   The pump speed part is a safety requirement, covered above, not an extra.
8. **Spare relays.** Aux4 to Aux6 still have generic labels and may be unused.
9. **Aqua Logic settings.** Possible only by stepping through menus, so it is slower and more
   fragile. Never automate the Configuration menu: it can reset the whole system.

## Build order

| Phase | Work | Done when |
|---|---|---|
| 0 | Remaining answers; find the `high` fault; add the pump relay board; fix the speed-change order in `PoolPump::on` | Every **[confirm]** is answered; all four speeds work |
| 1 (done) | Connect; record raw bytes without transmitting | Keep-alive frames with valid checksums |
| 2 | Parser, state, `GET /pool/status`, read-only | A day of readings matches the panel |
| 3 (works, not yet run 50 times) | Transmit: lights only | 50 of 50 commands end in the right state, with retries |
| 4 (built, not tried) | Pool/spa switching, someone watching the valves | 10 clean round trips |
| 5 | Pump coordination and freeze speed | Pump runs when Filter turns on by itself |
| 6 (built, not tried) | Thermostat, first logging its decisions without switching the relay | A day of sensible logged decisions; then each condition, and killing rpsump, shown to cut the heat |
| 7 (1 to 5 and 7 built, not tried) | Extras from the list above | Separate changes |

**Before phase 3,** lower the adapter's delay to 1 ms, or most presses may be lost. As root, in
`/etc/udev/rules.d/99-pool-controller.rules`, then replug the adapter:

```
ACTION=="add", SUBSYSTEM=="usb-serial", DRIVER=="ftdi_sio", ATTR{latency_timer}="1"
```

`cat /sys/bus/usb-serial/devices/ttyUSB0/latency_timer` should then say `1`. If presses don't
register at all, compare the port's `tx` byte count before and after one (`TIOCGICOUNT`). If
it rises, the Pi is sending: check the adapter's direction switching and the A/B wires next.

Phase 2 can start before the hardware is connected: the parser is tested with the vectors
above, then with recordings from phase 1. Tests cover split reads, bad checksums, escaped
bytes, resynchronising mid-frame, and a fake controller that ignores some key presses.

The thermostat needs only phases 1 and 2 (temperature, mode and Filter status), so it can
come before phases 3 and 4 if heating matters more than switching. The heat decision
does no I/O and is told the time, so every condition above has its own unit test. The age
limits leave plenty of room: the panel repeats its LEDs every 2 seconds and temperatures
every 16 to 20.

## Open questions

1. When was the pump made? After 10/15/20 means RS-485 control is possible.
2. Which timers are programmed on the Aqua Logic?

Answered 2026-12-27: the pump is a SuperMax VS; spillover appears to be off (see "Switching
pool and spa"); the cable run is 3 to 4 feet, far below the 500 ft limit, so it needs no
termination resistor.

## Sources

- [Aqua Logic PS-4/PS-8 installation manual](https://archive.org/download/manualsonline-id-baad3bd9-69ad-4e1b-ac13-d62dc0349e60/baad3bd9-69ad-4e1b-ac13-d62dc0349e60.pdf): terminals, relays, valves, heater logic
- [AQ-CO-SERIAL manual](https://royalswimmingpools.com/Merchant2/graphics/00000001/AQ-CO-SERIAL_manual.pdf): framing, checksum, LED bits, bus timing
- [Remote display manual](https://images.inyopools.com/cloud/documents/aql2-ww-ps-4.pdf): wiring and error messages
- [SuperFlo VS manual](https://www.royalswimmingpools.com/Merchant2/graphics/00000001/superflovs-variable-speed-pump-manual-english.pdf) and the later [VST/VS/SuperMax manual](https://cdn.shopify.com/s/files/1/0716/0591/1827/files/356292-superflovs-superflovst-supermaxvs-owners-manual.pdf): speed inputs, priming, RS-485 support
- [`swilson/aqualogic`](https://github.com/swilson/aqualogic) and its [RS-485 notes](https://github.com/swilson/aqualogic/wiki/RS%E2%80%90485-Notes): bus frame types, key codes, pin colours, 1 ms timing
- [Aqua Logic operation manual](https://images.inyopools.com/cloud/documents/aqualogicps4-operation-manual.pdf): button behaviour, service mode, wireless pairing, diagnostics
- [Heat Siphon EC mode sheet](https://www.heatsiphon.com/Downloadables/-PDF%20Instruction%20Sheets/EC%20Mode.pdf) and [owner's manual](https://www.heatsiphon.com/Downloadables/MANUALS/Owners-Manual.pdf): external control, maximum temperature, restart delay, flow and air limits
