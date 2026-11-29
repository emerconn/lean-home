#!/usr/bin/env python3
"""Record real HA 2026.11.2 behavior for Step 3 sub-step 5 (Template entities):
- template: sensor and binary_sensor (state-based, attributes, availability, icon, device_class, state_class)
- trigger-based template: sensor and binary_sensor (state trigger, this.state, trigger variables)
- state updates, availability transitions, and unavailable/error handling

Usage (inside ghcr.io/home-assistant/home-assistant:2026.11.2):
  docker run --rm -i --entrypoint python3 ghcr.io/home-assistant/home-assistant:2026.11.2 - \
    < compat/record-step3-template-entities.py > compat/fixtures/step3/template-entities.json
"""

import asyncio
import json
import logging
import shutil
import tempfile
from datetime import datetime
from typing import Any

from homeassistant import bootstrap, core, runner


def serialize_state(st: core.State | None) -> dict[str, Any] | None:
    if st is None:
        return None
    return {
        "entity_id": st.entity_id,
        "state": st.state,
        "attributes": {
            k: (
                v.isoformat()
                if isinstance(v, datetime)
                else (list(v) if isinstance(v, (set, tuple)) else v)
            )
            for k, v in st.attributes.items()
        },
    }


async def main():
    logging.disable(logging.CRITICAL)
    cfg_dir = tempfile.mkdtemp(prefix="ha-tmpl-")
    try:
        with open(f"{cfg_dir}/configuration.yaml", "w") as f:
            f.write(
                """homeassistant:
template:
  - sensor:
      - name: Power Watts
        unique_id: power_watts
        unit_of_measurement: "W"
        device_class: power
        state_class: measurement
        state: "{{ states('sensor.raw_a') | float(0) + states('sensor.raw_b') | float(0) }}"
        availability: "{{ states('sensor.raw_a') not in ['unavailable', 'unknown'] }}"
        icon: "{% if states('sensor.raw_a') | float(0) > 100 %}mdi:flash-alert{% else %}mdi:flash{% endif %}"
        attributes:
          raw_a: "{{ states('sensor.raw_a') }}"
          doubled: "{{ (states('sensor.raw_a') | float(0)) * 2 }}"
  - binary_sensor:
      - name: High Power
        unique_id: high_power
        device_class: problem
        state: "{{ states('sensor.power_watts') | float(0) > 150 }}"
        availability: "{{ states('sensor.power_watts') not in ['unavailable', 'unknown'] }}"
        attributes:
          threshold: 150
  - trigger:
      - trigger: state
        entity_id: sensor.pulse
    sensor:
      - name: Pulse Counter
        unique_id: pulse_counter
        state: "{{ (this.state | int(0)) + 1 }}"
        attributes:
          last_pulse: "{{ trigger.to_state.state if trigger.to_state is not none else 'none' }}"
"""
            )

        hass = await bootstrap.async_setup_hass(runner.RuntimeConfig(config_dir=cfg_dir))
        await hass.async_start()
        await hass.async_block_till_done()

        watched = [
            "sensor.power_watts",
            "binary_sensor.high_power",
            "sensor.pulse_counter",
        ]

        def snapshot(label: str) -> dict[str, Any]:
            return {
                "step": label,
                "states": {eid: serialize_state(hass.states.get(eid)) for eid in watched},
            }

        steps = [snapshot("initial_before_sources")]

        hass.states.async_set("sensor.raw_a", "80")
        hass.states.async_set("sensor.raw_b", "40")
        await hass.async_block_till_done()
        steps.append(snapshot("sources_80_40"))

        hass.states.async_set("sensor.raw_a", "120")
        await hass.async_block_till_done()
        steps.append(snapshot("raw_a_120_triggers_high_power_and_icon"))

        hass.states.async_set("sensor.raw_a", "unavailable")
        await hass.async_block_till_done()
        steps.append(snapshot("raw_a_unavailable"))

        hass.states.async_set("sensor.raw_a", "50")
        await hass.async_block_till_done()
        steps.append(snapshot("raw_a_recovered_50"))

        hass.states.async_set("sensor.pulse", "tick1")
        await hass.async_block_till_done()
        steps.append(snapshot("pulse_tick1"))

        hass.states.async_set("sensor.pulse", "tick2")
        await hass.async_block_till_done()
        steps.append(snapshot("pulse_tick2"))

        await hass.async_stop()
        out = {"ha_version": "2026.11.2", "steps": steps}
        print(json.dumps(out, indent=2, ensure_ascii=False))
    finally:
        shutil.rmtree(cfg_dir, ignore_errors=True)


asyncio.run(main())
