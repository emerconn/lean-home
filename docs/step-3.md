# Step 3 notes: the house's basics, native

What each part of roadmap step 3 built and how it was checked against HA. The checklist is in
[roadmap.md](roadmap.md#3-the-houses-basics-native); this page keeps the detail behind each checked
item.

## HTTP settings and reverse proxy

(Done: `crates/lean-home/src/http.rs`, `crates/lean-home/src/main.rs`.) Reads `.storage/http`
(`HTTPConfigStore` v3.1, `data.stable`: `use_x_forwarded_for` and `trusted_proxies` as IPv4/IPv6
addresses or CIDRs, defaulting to `false` / empty if missing). An axum middleware (`forwarded_middleware`)
matches HA's `forwarded_middleware`:

- Rejects `X-Forwarded-For` / `X-Forwarded-Proto` / `X-Forwarded-Host` with `400: Bad Request` when
  `use_x_forwarded_for` is `false` or the peer IP is not in `trusted_proxies`.
- Walks `X-Forwarded-For` right-to-left skipping trusted proxies and selects the rightmost untrusted
  address (or leftmost if all are trusted), and validates `X-Forwarded-Proto` (single value or
  hop-matched count, no empty items) and `X-Forwarded-Host` (non-empty, rightmost item).
- Attaches the resolved `ClientIp` to each request so `/auth/providers` (`preselect_remember_me`),
  `/auth/login_flow` (`LoginGuard` backoff and flow IP binding), and `/auth/token` (`last_used_ip`)
  use the real client address.

Checked against HA 2026.11.2's `compat/fixtures/step3/http-proxy.json` (`compat/record-step3-http.py`)
in `http::tests` and over real sockets in `e2e_tests::login_backoff_behind_trusted_proxy`.
Binary size and memory measurements were not taken for this PR.

## Storage dashboards and `/local`

(Done: `crates/lean-home/src/lovelace.rs`, `crates/lean-home/src/ws.rs`, `crates/lean-home/src/http.rs`,
`crates/lean-home/src/main.rs`.)

- **Storage dashboards & resources (`lovelace.rs`, `ws.rs`)**: loads and atomically persists
  `.storage/lovelace`, `.storage/lovelace.<id>`, `.storage/lovelace_dashboards`, and
  `.storage/lovelace_resources` (`version: 1, minor_version: 1`), implements `lovelace/info`,
  `lovelace/config` (`get`/`save`/`delete`), `lovelace/dashboards/{list,create,update,delete}`
  (with `slugify` dashboard IDs and admin-only mutations), and
  `lovelace/resources{,/create,/update,/delete}` (32-hex IDs, `res_type` -> `type`), fires
  `lovelace_updated` on config save/delete, and registers storage dashboards in `get_panels`
  (filtering `require_admin` panels for non-admins).
- **`/local` static serving (`http.rs`)**: serves `config_dir/www/` under `/local` via
  `ServeDir` (with path traversal protection returning 404 and `Cache-Control: public,
  max-age=2678400` on successful responses).

Checked against HA 2026.11.2's `compat/fixtures/step3/lovelace-local.json`
(`compat/record-step3-lovelace.py`) in `lovelace::tests::storage_files_load_and_persist_like_ha`
and over real HTTP/WebSocket in `e2e_tests::lovelace_and_local_match_ha_recording`. Binary size and
memory measurements were not taken for this PR.

## Sun, person, and zone

(Done: `crates/lean-home/src/sun.rs`, `crates/lean-home/src/zone.rs`, `crates/lean-home/src/person.rs`,
`crates/lean-home/src/condition.rs`, `crates/lean-home/src/config.rs`, `crates/lean-home/src/ws.rs`,
`crates/lean-home/src/main.rs`.)

- **`sun` (`sun.rs`)**: computes `sun.sun` (`above_horizon` / `below_horizon`, `next_dawn`,
  `next_dusk`, `next_midnight`, `next_noon`, `next_rising`, `next_setting`, `elevation`, `azimuth`,
  `rising`) and the 6 `sensor.sun_next_*` timestamp sensors using `astral` 2.2 formulas, updating
  every 60 seconds.
- **`zone` (`zone.rs`, `condition.rs`, `ws.rs`)**: creates `zone.home` from core config, loads YAML
  `zone:` entries and `.storage/zone` (`version: 1, minor_version: 1`), implements
  `zone/{list,create,update,delete}` WS commands, and implements the `zone` condition (haversine
  radius + `gps_accuracy` and state/zone name matching).
- **`person` (`person.rs`, `ws.rs`)**: loads YAML `person:` entries and `.storage/person`,
  implements `person/{list,create,update,delete}` WS commands, and listens to `device_tracker.*`
  state changes to update `person.*` states/attributes and `zone.*` `persons` lists/counts.

Checked against HA 2026.11.2's `compat/fixtures/step3/sun-person-zone.json`
(`compat/record-step3-sun-person-zone.py`) in `sun::tests::sun_entities_match_ha_step3_fixture` and
`person::tests::person_and_zone_match_ha_step3_fixture`. Binary size and memory measurements were
not taken for this PR.

## Helpers and light groups

(Done: `crates/lean-home/src/helpers.rs`, `crates/lean-home/src/group.rs`,
`crates/lean-home/src/config.rs`, `crates/lean-home/src/services.rs`, `crates/lean-home/src/ws.rs`,
`crates/lean-home/src/restore.rs`, `crates/lean-home/src/main.rs`.)

- **Input helpers (`helpers.rs`, `config.rs`, `ws.rs`, `services.rs`, `restore.rs`)**: loads
  `input_boolean`, `input_select`, `input_number`, `input_text`, and `input_datetime` from
  `configuration.yaml` (including package dict merging) and `.storage/input_*` (`version: 1`,
  `minor_version: 2` for `input_select`, `1` for the rest), implements WS `*/list`, `*/create`,
  `*/update`, and `*/delete` (with `slugify` unique IDs and atomic storage persistence), restores
  last states via `.storage/core.restore_state` when `initial` is omitted, and handles all helper
  services (`input_boolean.{turn_on,turn_off,toggle}`, `homeassistant.{turn_on,turn_off,toggle}`,
  `input_select.{select_option,select_next,select_previous,select_first,select_last,set_options}`,
  `input_number.{set_value,increment,decrement}`, `input_text.set_value`, and
  `input_datetime.set_datetime`).
- **Light groups (`group.rs`, `services.rs`, `ws.rs`)**: loads enabled `group` config entries with
  `group_type: "light"` from `.storage/core.config_entries`, aggregates state (`on`/`off`),
  `supported_color_modes`, `color_mode`, averaged `brightness` and color attributes, and
  `supported_features`, subscribes to member `state_changed` events to recompute on changes, and
  forwards `light.{turn_on,turn_off,toggle}` calls to member lights.

Checked against HA 2026.11.2's `compat/fixtures/step3/helpers-groups.json`
(`compat/record-step3-helpers.py`) in `helpers::tests::replay_helpers_fixture` and
`group::tests::replay_light_group_fixture`, plus `group::tests::light_group_service_forwarding`.
Binary size and memory measurements were not taken for this PR.

## Template entities (`template:`)

- **State-based and trigger-based `sensor` / `binary_sensor` (`template_entity.rs`, `config.rs`,
  `automation.rs`, `main.rs`)**: loads `template:` blocks from `configuration.yaml` (including
  package list merging), resolves `unique_id` against `.storage/core.entity_registry` (respecting
  `disabled_by`), supports `availability`, `icon`, `entity_picture`, `attributes` (scalar and
  nested templates), `device_class`, `unit_of_measurement`, `state_class`, `this.state`, and
  `trigger` / `condition` blocks via `automation::spawn_triggers`. State-based entities re-evaluate
  reactively from `template::Listeners` (including chained template entities and minute-tick
  timers when `listeners.time` is set); trigger-based entities start at `unknown` (or restored
  state) and update when their triggers fire.

Checked against HA 2026.11.2's `compat/fixtures/step3/template-entities.json`
(`compat/record-step3-template-entities.py`) in
`template_entity::tests::step3_template_entities_replay_ha_recording` and
`template_entity::tests::package_merge_and_trigger_condition`. Binary size and memory
measurements were not taken for this PR.

## `command_line`, `rest`, and `rest_command`

(Done: `crates/lean-home/src/command_line.rs`, `crates/lean-home/src/rest.rs`,
`crates/lean-home/src/http_client.rs`, `crates/lean-home/src/config.rs`,
`crates/lean-home/src/services.rs`, `crates/lean-home/src/ws.rs`,
`crates/lean-home/src/main.rs`.)

- **`command_line` (`command_line.rs`, `config.rs`)**: loads `command_line:` `sensor` and
  `binary_sensor` entries (including package list merging), executes commands via `sh -c` with
  templated `command`, `command_timeout` (default 15 s), `scan_interval` (default 60 s),
  `value_template`, `json_attributes`, `availability`, and `payload_on`/`payload_off` for binary
  sensors, setting failed or timed-out commands to `unknown`.
- **`rest` (`rest.rs`, `http_client.rs`, `config.rs`)**: loads `rest:` resource entries (HTTP/HTTPS
  via `hyper` + `tokio-rustls` with `verify_ssl`, `GET`/`POST`/other methods, templated
  `resource_template`/`headers`/`payload`, HTTP basic auth, `timeout`, `scan_interval`) with
  `sensor` and `binary_sensor` entities (`value_template`, `json_attributes`,
  `json_attributes_path` JSONPath, `availability`), marking sensors `unknown` and binary sensors
  `off` on HTTP >= 400 or transport errors.
- **`rest_command` and `homeassistant.update_entity` (`rest.rs`, `services.rs`, `ws.rs`)**:
  registers `rest_command.*` services (templated `url`, `headers`, `payload`, `content_type`, basic
  auth, `verify_ssl`, `timeout`) with `return_response` support (`content`, `status`, `headers`),
  and supports `homeassistant.update_entity` for on-demand refreshes.

Checked against HA 2026.11.2's `compat/fixtures/step3/command-rest.json`
(`compat/record-step3-command-rest.py`) in `rest::tests::replay_command_rest_fixture_matches_ha`
(against a local `axum` mock HTTP server), plus `rest::tests::rest_post_basic_auth_and_jsonpath` and
`command_line::tests::timeout_and_availability`. Binary size and memory measurements were not taken
for this PR.
