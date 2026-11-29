#!/usr/bin/env python3
"""Record real HA 2026.11.2 behavior for Step 3 sub-step 4 (Helpers & Light Groups):
- input_select, input_number, input_boolean, input_text, input_datetime:
  YAML config, UI/storage (.storage/input_* + WS */list, */create), states, attributes, services
- group config entries (light group):
  .storage/core.config_entries format, state/attribute aggregation, light.turn_on/turn_off forwarding

Usage (inside ghcr.io/home-assistant/home-assistant:2026.11.2):
  docker run --rm -i --entrypoint python3 ghcr.io/home-assistant/home-assistant:2026.11.2 - \
    < compat/record/helpers-groups.py > compat/fixtures/helpers-groups/cases.json
"""

import asyncio
import json
import logging
import os
import shutil
import socket
import tempfile
from datetime import datetime
from typing import Any

import aiohttp
from homeassistant import bootstrap, config_entries, core, runner
from homeassistant.components.group.light import LightGroup
from homeassistant.helpers import entity_platform


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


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


async def ws_call(
    ws: aiohttp.ClientWebSocketResponse, msg_id: int, payload: dict[str, Any]
) -> dict[str, Any]:
    await ws.send_json({"id": msg_id, **payload})
    while True:
        msg = await ws.receive_json()
        if msg.get("id") == msg_id:
            return msg


async def main():
    logging.disable(logging.CRITICAL)
    port = free_port()
    cfg_dir = tempfile.mkdtemp(prefix="ha-helpers-")
    try:
        with open(f"{cfg_dir}/configuration.yaml", "w") as f:
            f.write(
                f"""homeassistant:
http:
  server_host: 127.0.0.1
  server_port: {port}
input_boolean:
  yaml_bool:
    name: YAML Bool
    initial: true
    icon: mdi:toggle-switch
input_select:
  yaml_mode:
    name: YAML Mode
    options: [Eco, Comfort, Away]
    initial: Comfort
input_number:
  yaml_target:
    name: YAML Target
    min: 10
    max: 30
    step: 0.5
    initial: 21.5
    unit_of_measurement: "°C"
    mode: box
input_text:
  yaml_note:
    name: YAML Note
    min: 0
    max: 50
    initial: "hello"
input_datetime:
  yaml_dt:
    name: YAML DateTime
    has_date: true
    has_time: true
    initial: "2026-11-24 08:30:00"
  yaml_date_only:
    name: YAML Date Only
    has_date: true
    has_time: false
    initial: "2026-11-24"
  yaml_time_only:
    name: YAML Time Only
    has_date: false
    has_time: true
    initial: "07:15:00"
group:
"""
            )

        hass = await bootstrap.async_setup_hass(runner.RuntimeConfig(config_dir=cfg_dir))
        await hass.async_start()
        await hass.async_block_till_done()

        user = await hass.auth.async_create_user("Recorder", group_ids=["system-admin"])
        rt = await hass.auth.async_create_refresh_token(user, "recorder")
        access_token = hass.auth.async_create_access_token(rt)

        initial_states = {
            eid: serialize_state(hass.states.get(eid))
            for eid in sorted(hass.states.async_entity_ids())
            if eid.startswith("input_")
        }

        ws_results: list[dict[str, Any]] = []
        async with aiohttp.ClientSession() as session:
            async with session.ws_connect(
                f"http://127.0.0.1:{port}/api/websocket"
            ) as ws:
                await ws.receive_json()
                await ws.send_json({"type": "auth", "access_token": access_token})
                auth_ok = await ws.receive_json()
                assert auth_ok["type"] == "auth_ok", auth_ok

                mid = 1

                async def call(name: str, req: dict[str, Any]):
                    nonlocal mid
                    res = await ws_call(ws, mid, req)
                    mid += 1
                    ws_results.append({"name": name, "request": req, "response": res})
                    return res

                await call(
                    "input_boolean_create",
                    {"type": "input_boolean/create", "name": "UI Bool", "icon": "mdi:check"},
                )
                await call("input_boolean_list", {"type": "input_boolean/list"})

                await call(
                    "input_select_create",
                    {
                        "type": "input_select/create",
                        "name": "UI Select",
                        "options": ["A", "B", "C"],
                    },
                )
                await call("input_select_list", {"type": "input_select/list"})

                await call(
                    "input_number_create",
                    {
                        "type": "input_number/create",
                        "name": "UI Number",
                        "min": 0,
                        "max": 100,
                        "step": 5,
                        "mode": "slider",
                    },
                )
                await call("input_number_list", {"type": "input_number/list"})

                await call(
                    "input_text_create",
                    {"type": "input_text/create", "name": "UI Text", "min": 1, "max": 20},
                )
                await call("input_text_list", {"type": "input_text/list"})

                await call(
                    "input_datetime_create",
                    {
                        "type": "input_datetime/create",
                        "name": "UI DateTime",
                        "has_date": True,
                        "has_time": True,
                    },
                )
                await call("input_datetime_list", {"type": "input_datetime/list"})

        # Exercise helper services
        service_steps: list[dict[str, Any]] = []

        async def call_svc(label: str, domain: str, service: str, data: dict[str, Any], entity_id: str):
            await hass.services.async_call(domain, service, data, blocking=True)
            await hass.async_block_till_done()
            service_steps.append(
                {
                    "step": label,
                    "call": f"{domain}.{service}",
                    "data": data,
                    "state": serialize_state(hass.states.get(entity_id)),
                }
            )

        await call_svc("bool_toggle", "input_boolean", "toggle", {"entity_id": "input_boolean.yaml_bool"}, "input_boolean.yaml_bool")
        await call_svc("bool_turn_on", "input_boolean", "turn_on", {"entity_id": "input_boolean.yaml_bool"}, "input_boolean.yaml_bool")
        await call_svc("select_option", "input_select", "select_option", {"entity_id": "input_select.yaml_mode", "option": "Away"}, "input_select.yaml_mode")
        await call_svc("select_next_cycle", "input_select", "select_next", {"entity_id": "input_select.yaml_mode", "cycle": True}, "input_select.yaml_mode")
        await call_svc("select_previous", "input_select", "select_previous", {"entity_id": "input_select.yaml_mode"}, "input_select.yaml_mode")
        await call_svc("select_last", "input_select", "select_last", {"entity_id": "input_select.yaml_mode"}, "input_select.yaml_mode")
        await call_svc("select_first", "input_select", "select_first", {"entity_id": "input_select.yaml_mode"}, "input_select.yaml_mode")
        await call_svc("number_increment", "input_number", "increment", {"entity_id": "input_number.yaml_target"}, "input_number.yaml_target")
        await call_svc("number_set_value", "input_number", "set_value", {"entity_id": "input_number.yaml_target", "value": 18.5}, "input_number.yaml_target")
        await call_svc("text_set_value", "input_text", "set_value", {"entity_id": "input_text.yaml_note", "value": "updated"}, "input_text.yaml_note")
        await call_svc(
            "datetime_set_datetime",
            "input_datetime",
            "set_datetime",
            {"entity_id": "input_datetime.yaml_dt", "datetime": "2026-12-01 14:45:00"},
            "input_datetime.yaml_dt",
        )
        await call_svc(
            "datetime_set_date_only",
            "input_datetime",
            "set_datetime",
            {"entity_id": "input_datetime.yaml_date_only", "date": "2026-12-25"},
            "input_datetime.yaml_date_only",
        )
        await call_svc(
            "datetime_set_time_only",
            "input_datetime",
            "set_datetime",
            {"entity_id": "input_datetime.yaml_time_only", "time": "22:00:00"},
            "input_datetime.yaml_time_only",
        )

        # Light group via config entry
        hass.states.async_set(
            "light.lamp_1",
            "on",
            {"brightness": 100, "color_mode": "brightness", "supported_color_modes": ["brightness"]},
        )
        hass.states.async_set(
            "light.lamp_2",
            "off",
            {"color_mode": None, "supported_color_modes": ["brightness"]},
        )
        await hass.async_block_till_done()

        entry = config_entries.ConfigEntry(
            version=1,
            minor_version=1,
            domain="group",
            title="Living Lights",
            data={},
            options={
                "group_type": "light",
                "name": "Living Lights",
                "entities": ["light.lamp_1", "light.lamp_2"],
                "hide_members": False,
            },
            source="user",
            unique_id=None,
            discovery_keys={},
            subentries_data=None,
        )
        await hass.config_entries.async_add(entry)
        await hass.async_block_till_done()

        group_steps: list[dict[str, Any]] = [
            {"step": "one_on_one_off", "group": serialize_state(hass.states.get("light.living_lights"))}
        ]
        hass.states.async_set(
            "light.lamp_2",
            "on",
            {"brightness": 200, "color_mode": "brightness", "supported_color_modes": ["brightness"]},
        )
        await hass.async_block_till_done()
        group_steps.append(
            {"step": "both_on_avg_brightness", "group": serialize_state(hass.states.get("light.living_lights"))}
        )
        hass.states.async_set("light.lamp_1", "off", {"supported_color_modes": ["brightness"]})
        hass.states.async_set("light.lamp_2", "off", {"supported_color_modes": ["brightness"]})
        await hass.async_block_till_done()
        group_steps.append(
            {"step": "both_off", "group": serialize_state(hass.states.get("light.living_lights"))}
        )

        await hass.async_stop()

        storage_files = {}
        for fname in sorted(os.listdir(f"{cfg_dir}/.storage")):
            if fname.startswith("input_") or fname == "core.config_entries":
                with open(f"{cfg_dir}/.storage/{fname}") as f:
                    storage_files[fname] = json.load(f)

        out = {
            "ha_version": "2026.11.2",
            "initial_yaml_states": initial_states,
            "ws": ws_results,
            "service_steps": service_steps,
            "light_group_steps": group_steps,
            "storage_files": storage_files,
        }
        print(json.dumps(out, indent=2, ensure_ascii=False))
    finally:
        shutil.rmtree(cfg_dir, ignore_errors=True)


asyncio.run(main())
