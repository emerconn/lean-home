#!/usr/bin/env python3
"""Record real HA 2026.11.2 behavior for Step 3 sub-step 3 (sun, person, zone):
- sun.sun state + attributes + sun sensor/binary_sensor entities
- zone.home + YAML zones + UI/storage zones (zone/list, zone/create, zone/update, zone/delete)
- person YAML + UI/storage (person/list, person/create, person/update, person/delete)
- person state resolution from device_tracker states (home, not_home, GPS in zone, passive zone, zone.persons attribute)

Usage (inside ghcr.io/home-assistant/home-assistant:2026.11.2):
  docker run --rm -i --entrypoint python3 ghcr.io/home-assistant/home-assistant:2026.11.2 - \
    < compat/record-step3-sun-person-zone.py > compat/fixtures/step3/sun-person-zone.json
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
from homeassistant import bootstrap, core, runner


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def serialize_state(st: core.State) -> dict[str, Any]:
    return {
        "entity_id": st.entity_id,
        "state": st.state,
        "attributes": {
            k: (v.isoformat() if isinstance(v, datetime) else v)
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
    cfg_dir = tempfile.mkdtemp(prefix="ha-spz-")
    try:
        with open(f"{cfg_dir}/configuration.yaml", "w") as f:
            f.write(
                f"""homeassistant:
  name: Test Home
  latitude: 51.5074
  longitude: -0.1278
  elevation: 11
  time_zone: UTC
http:
  server_host: 127.0.0.1
  server_port: {port}
sun:
zone:
  - name: Work
    latitude: 51.5150
    longitude: -0.1400
    radius: 150
    icon: mdi:briefcase
  - name: Secret Spot
    latitude: 51.5300
    longitude: -0.1000
    radius: 100
    passive: true
person:
  - name: Alice
    id: alice
    device_trackers:
      - device_tracker.alice_phone
"""
            )

        hass = await bootstrap.async_setup_hass(runner.RuntimeConfig(config_dir=cfg_dir))
        await hass.async_start()
        await hass.async_block_till_done()

        user = await hass.auth.async_create_user("Bob User", group_ids=["system-admin"])
        rt = await hass.auth.async_create_refresh_token(user, "recorder")
        access_token = hass.auth.async_create_access_token(rt)

        # Capture all sun.* and sun-platform sensor/binary_sensor states
        sun_states = [
            serialize_state(st)
            for st in sorted(hass.states.async_all(), key=lambda s: s.entity_id)
            if st.entity_id == "sun.sun" or "sun_" in st.entity_id
        ]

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

                await call("zone_list_initial", {"type": "zone/list"})
                await call(
                    "zone_create",
                    {
                        "type": "zone/create",
                        "name": "Gym",
                        "latitude": 51.5000,
                        "longitude": -0.1200,
                        "radius": 100,
                        "icon": "mdi:dumbbell",
                        "passive": False,
                    },
                )
                await call("zone_list_after_create", {"type": "zone/list"})

                await call("person_list_initial", {"type": "person/list"})
                await call(
                    "person_create",
                    {
                        "type": "person/create",
                        "name": "Bob",
                        "user_id": user.id,
                        "device_trackers": ["device_tracker.bob_phone"],
                    },
                )
                await call("person_list_after_create", {"type": "person/list"})

        # Exercise device_tracker -> person + zone.persons transitions
        tracking_steps: list[dict[str, Any]] = []

        async def set_tracker(step: str, entity_id: str, state: str, attrs: dict[str, Any]):
            hass.states.async_set(entity_id, state, attrs)
            await hass.async_block_till_done()
            tracking_steps.append(
                {
                    "step": step,
                    "tracker_set": {"entity_id": entity_id, "state": state, "attributes": attrs},
                    "persons": [
                        serialize_state(st)
                        for st in sorted(hass.states.async_all("person"), key=lambda s: s.entity_id)
                    ],
                    "zones": [
                        serialize_state(st)
                        for st in sorted(hass.states.async_all("zone"), key=lambda s: s.entity_id)
                    ],
                }
            )

        await set_tracker("alice_home_state", "device_tracker.alice_phone", "home", {})
        await set_tracker(
            "alice_gps_in_work_zone",
            "device_tracker.alice_phone",
            "not_home",
            {"source_type": "gps", "latitude": 51.5150, "longitude": -0.1400, "gps_accuracy": 10},
        )
        await set_tracker(
            "alice_gps_in_passive_zone",
            "device_tracker.alice_phone",
            "not_home",
            {"source_type": "gps", "latitude": 51.5300, "longitude": -0.1000, "gps_accuracy": 10},
        )
        await set_tracker(
            "alice_gps_away",
            "device_tracker.alice_phone",
            "not_home",
            {"source_type": "gps", "latitude": 51.6000, "longitude": -0.3000, "gps_accuracy": 10},
        )
        await set_tracker(
            "bob_gps_in_gym_zone",
            "device_tracker.bob_phone",
            "not_home",
            {"source_type": "gps", "latitude": 51.5000, "longitude": -0.1200, "gps_accuracy": 15},
        )

        storage_files = {}
        for fname in ("person", "zone"):
            p = f"{cfg_dir}/.storage/{fname}"
            if os.path.exists(p):
                with open(p) as f:
                    storage_files[fname] = json.load(f)

        await hass.async_stop()
        out = {
            "ha_version": "2026.11.2",
            "sun_entities": sun_states,
            "ws": ws_results,
            "tracking_steps": tracking_steps,
            "storage_files": storage_files,
        }
        print(json.dumps(out, indent=2, ensure_ascii=False))
    finally:
        shutil.rmtree(cfg_dir, ignore_errors=True)


asyncio.run(main())
