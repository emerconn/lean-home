# compat

Recorded traffic from real Home Assistant, used as the reference that lean-home must match.
The HA, frontend and Mosquitto versions are pinned in [`versions.env`](versions.env); see
[`docs/compatibility.md`](../docs/compatibility.md) for upgrading them.

`fixtures/frontend-load/` is one frontend session against HA **2026.11.2** (frontend **20261028.6**):
log in through the real login form, wait for the dashboard, toggle `light.kitchen`.
`http.jsonl` holds the `/`, `/auth/*`, `/api/*` and `/.well-known/*` requests, `ws.jsonl` every WebSocket frame
(`send`/`recv`), and `index.html` the page as HA renders it. Tokens, auth codes, PKCE values,
timestamps (ISO → `<ts>`, epoch → `0`), ULIDs and 32-hex ids are replaced with placeholders.
HA coalesces WS messages into arrays depending on timing, so compare per message, not per frame.

Re-record with `compat/capture.sh` (needs docker, curl, jq, node, `/usr/bin/chromium`, and
`npm i puppeteer-core` in `bench/.work/node`). Config and temp files go to `bench/.work/capture`.

## MQTT discovery

`fixtures/mqtt-discovery/` is the same HA with the MQTT integration on a Mosquitto broker
(`eclipse-mosquitto:2`) and five retained discovery configs on one device "Demo Device": a
default-schema light with brightness, a JSON-schema light (sent with abbreviated keys and `~`),
a switch, a temperature sensor with a `value_template`, and a door binary_sensor. A small
responder echoes each command to its state topic, like a real device. The browser toggles both
lights and the switch and sets the first light to 50 %; then the sensor and door change and the
device goes offline (`lh/status` → `offline`).

- `ws.jsonl`, `http.jsonl`: the frontend session, as above.
- `mqtt.jsonl`: every MQTT message in broker order (`topic`, `payload`, `retain`, `qos`).
- `broker-subscriptions.txt`: the topics HA subscribed to, in order, with QoS.
- `core.config_entries.json`, `core.entity_registry.json`, `core.device_registry.json`: the
  `.storage` files HA wrote, which lean-home must read. The `automations` scenario also keeps
  `core.restore_state.json`, the last states HA stored at shutdown, which lean-home restores from
  and must write the same way (`compare.py` checks its automation and script entries).

Re-record with `compat/capture-mqtt.sh` (same requirements; temp files and the broker log go to
`bench/.work/capture-mqtt-discovery`).

## Automations, scripts and templates

`fixtures/automations/` is the MQTT setup above plus the automations and script in
`compat/automations/` (copied into HA's config): a state trigger with a state condition, an MQTT
trigger that runs a script with a field, and a time trigger at 03:00 with a template condition, which
never fires during the recording (its entity, config and `automation.turn_off` still are). The
script turns a light on, waits 1 s and `choose`s by the fan's state. The browser opens a
`render_template` subscription (`states()`, `is_state`, `state_attr`, `float(0)`, `iif`) that stays
open while the steps run, and five that show how HA reports problems: `'abc' | float` with and
without `report_errors`, `nope.attr` (undefined), `nope` in strict mode, and `{{ nope }} x`
(renders, with a warning). Then: fan on (fires the state automation), an MQTT button press (fires the
script), fan off, door open, `automation.trigger` (now blocked by its condition), `script.blink`
(takes the `default` branch). Then it opens the automation list, editor and trace pages and the
script list, editor and trace page. Last, the editors save over REST, as their Save buttons do:
the nightly automation moves to 04:00, a new automation is added and fired by the door closing, a
new script is added and run, both are deleted, and one is read back (404). Same files as
`mqtt-discovery`, plus `automations.saved.yaml` and `scripts.saved.yaml`: the files HA wrote.

`configuration.json` is HA's own loader's result for `compat/automations/configuration.yaml`
(`annotatedyaml` in the HA image); `config.rs` tests that lean-home's loader gives the same.

Re-record with `compat/capture-mqtt.sh automations`. Two recordings differ only in set-ordered data,
e.g. `render_template`'s `listeners.entities`. In CI.

## Packages

`fixtures/packages/merged.json` is HA's own config loader (`async_hass_config_yaml`, which merges
`homeassistant: packages:`) run on `compat/packages/`: a main config with automations and a
script, and packages that append automations, merge scripts (one into a script the main config
has), use labelled keys, have empty or falsy entries, and two that HA refuses (a name that isn't a
slug, a script list). It holds the automation and script keys HA ends with and the errors it logs;
`config.rs` must merge the same. Regenerate with:

```bash
docker run --rm -i -v "$PWD/compat/packages:/c:ro" --entrypoint python3 "$HA_IMAGE" - \
  < compat/packages-config.py > compat/fixtures/packages/merged.json
```

## YAML dump cases

`fixtures/yaml-dump/cases.jsonl` is HA's own YAML dumper (annotatedyaml's `dump`, as the config
editors write `automations.yaml` and `scripts.yaml`) run over tricky values: YAML 1.1 words and
numbers that must be quoted, indicators, quotes, Unicode, line breaks, folding at 80 columns.
`yaml_dump.rs` must write the same. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/yaml-dump-cases.py \
  > compat/fixtures/yaml-dump/cases.jsonl
```

## Template cases

`fixtures/templates/cases.jsonl` is every literal template in HA's own template tests
(`tests/helpers/template/` at `HA_VERSION`), each rendered by HA with the states its test set
and a frozen clock (2026-11-24 12:00 UTC): the text, the parsed result, the error, the
listeners and the names it uses. `template_ha_cases.rs` replays them through lean-home.
Regenerate with:

```bash
git clone -q --filter=blob:none --sparse --depth 1 --branch "$HA_VERSION" https://github.com/home-assistant/core bench/.work/ha-core-tests
git -C bench/.work/ha-core-tests sparse-checkout set tests/helpers/template
docker run --rm -v "$PWD/bench/.work/ha-core-tests/tests/helpers/template:/tests:ro" \
  -v "$PWD/compat/template-cases.py:/gen.py:ro" --entrypoint python3 "$HA_IMAGE" /gen.py /tests \
  > compat/fixtures/templates/cases.jsonl
```

The generator only parses the test files (Python's `ast`); it never runs them.

## Step 2 trigger and condition cases

`fixtures/step2/pr2-triggers-conditions.json` records real HA 2026.11.2 trigger events
(`numeric_state`, `template`, `homeassistant` start/shutdown), `time_pattern` matches, and
`time` condition evaluations (including overnight wrap, weekday, and `entity_id` bounds).
`automation.rs` and `condition.rs` replay them in unit tests. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-pr2.py \
  > compat/fixtures/step2/pr2-triggers-conditions.json
```

## Blueprints

`fixtures/step2/pr4-blueprints.json` records HA's `use_blueprint` substitution, validation,
service calls and traces for `homeassistant/motion_light.yaml` and
`homeassistant/notify_leaving_zone.yaml`. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-pr4.py \
  > compat/fixtures/step2/pr4-blueprints.json
```

## Step 2 sun fixture

`fixtures/step2/pr5-sun.json` records HA's `astral` 2.2 sunrise/sunset times (for London and
Austin, with positive and negative offsets) and `sun` condition evaluations across five UTC
timestamps. `sun.rs` and `condition.rs` test against it. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-pr5.py \
  > compat/fixtures/step2/pr5-sun.json
```

## Replay and compare

`compat/replay.sh <scenario>` runs the same scenario against lean-home (same login, browser steps,
and for MQTT the same broker, devices and responder, from `mqtt-scenario.sh`) into
`bench/.work/replay/<scenario>/`; `compat/make-config.py` builds its config dir from the fixtures.
`compat/compare.py <scenario> compat/fixtures/<scenario> bench/.work/replay/<scenario>` then
checks it per message against the recording and exits non-zero on any difference. Its tolerances
(set-ordered data in HA, the demo entities, unimplemented commands) are listed in the script. CI
runs all three scenarios (`.github/workflows/compat.yaml`). Locally, set `FRONTEND` to a
`hass_frontend` dir and `CHROMIUM` if Chromium isn't at `/usr/bin/chromium`.

## Step 2 action & event recording

`fixtures/step2/pr3-actions-events.json` is recorded from `HA_IMAGE` with `compat/record-pr3.py`:
it captures `event` triggers and `event` actions, `repeat` (`count`, `for_each`, `while`,
`until`), `sequence`, `parallel`, `wait_template` (immediate, timeout continue/abort), and
`wait_for_trigger` (matched, timeout). `script.rs` replays it in `pr3_actions_and_events_replay_like_ha`.

## Step 3 HTTP proxy fixture

`fixtures/step3/http-proxy.json` records HA 2026.11.2's `.storage/http` (`HTTPConfigStore` v3.1)
schema and `forwarded_middleware` behavior (`use_x_forwarded_for`, `trusted_proxies`,
`X-Forwarded-For`/`Proto`/`Host` parsing and 400 rejections). `http.rs` replays it in unit tests.
Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-step3-http.py \
  > compat/fixtures/step3/http-proxy.json
```

## Step 3 Lovelace and `/local` fixture

`fixtures/step3/lovelace-local.json` records HA 2026.11.2's `/local/*` HTTP serving (`www/`),
`lovelace/info`, `lovelace/config{,/save,/delete}`, `lovelace/dashboards/*`, `lovelace/resources/*`,
and `.storage/lovelace*` schemas. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-step3-lovelace.py \
  > compat/fixtures/step3/lovelace-local.json
```

## Step 3 sun, person, and zone fixture

`fixtures/step3/sun-person-zone.json` records HA 2026.11.2's `sun.sun` + 6 `sensor.sun_next_*`
entities, `zone/{list,create}` and `person/{list,create}` WS commands, and
`device_tracker` -> `person` / `zone` state and attribute updates. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-step3-sun-person-zone.py \
  > compat/fixtures/step3/sun-person-zone.json
```

## Step 3 helpers & light groups

`fixtures/step3/helpers-groups.json` records HA 2026.11.2's `input_boolean`, `input_select`,
`input_number`, `input_text`, and `input_datetime` (YAML config, `.storage/input_*` UI storage,
WS `*/create` and `*/list`, and services) plus `group` light group config entries (`.storage/core.config_entries`
and state/brightness aggregation). `helpers.rs` and `group.rs` replay it in unit tests. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-step3-helpers.py \
  > compat/fixtures/step3/helpers-groups.json
```

## Step 3 template entities fixture

`fixtures/step3/template-entities.json` records real HA 2026.11.2 behavior for state-based
`template:` `sensor` and `binary_sensor` (availability, dynamic icon, attributes, `unavailable`
transitions) and trigger-based `template:` entities (`this.state`, `trigger.to_state`).
`template_entity.rs` replays it in `step3_template_entities_replay_ha_recording`. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-step3-template-entities.py \
  > compat/fixtures/step3/template-entities.json
```

## Step 3 command_line, rest, and rest_command

`fixtures/step3/command-rest.json` records HA's `command_line` sensors/binary_sensors (including
failing commands and `json_attributes`), `rest` sensors/binary_sensors (including
`json_attributes_path` and 500 error recovery via `homeassistant.update_entity`), and
`rest_command` (templated payload/headers and `return_response=True`). `rest.rs` replays it in
`replay_command_rest_fixture_matches_ha` against a local mock HTTP server. Regenerate with:

```bash
docker run --rm -i --entrypoint python3 "$HA_IMAGE" - < compat/record-step3-command-rest.py \
  > compat/fixtures/step3/command-rest.json
```
