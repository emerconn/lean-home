#!/usr/bin/env python3
"""Record real HA 2026.11.2 behavior for Step 3 sub-step 6 (command_line & rest):
- command_line sensor (command, value_template, json_attributes, unit_of_measurement, failing command)
- command_line binary_sensor (payload_on/payload_off)
- rest sensor & binary_sensor (local HTTP server, value_template, json_attributes, json_attributes_path, 500 error)
- rest_command (templated payload/headers, service call, return_response=True)

Usage (inside ghcr.io/home-assistant/home-assistant:2026.11.2):
  docker run --rm -i --entrypoint python3 ghcr.io/home-assistant/home-assistant:2026.11.2 - \
    < compat/record-step3-command-rest.py > compat/fixtures/step3/command-rest.json
"""

import asyncio
import json
import logging
import shutil
import socket
import tempfile
from datetime import datetime
from typing import Any

from aiohttp import web
from homeassistant import bootstrap, core, runner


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


async def main():
    logging.disable(logging.CRITICAL)
    mock_port = free_port()
    received_commands: list[dict[str, Any]] = []
    fail_rest = False

    mock_app = web.Application()

    async def get_status(request: web.Request) -> web.Response:
        if fail_rest:
            return web.Response(status=500, text="Internal Error")
        return web.json_response(
            {
                "status": "ok",
                "metrics": {"temp": 23.4, "humidity": 48},
                "active": True,
            }
        )

    async def post_action(request: web.Request) -> web.Response:
        body = await request.text()
        received_commands.append(
            {
                "method": request.method,
                "path": request.path,
                "auth": request.headers.get("Authorization"),
                "content_type": request.headers.get("Content-Type"),
                "body": body,
            }
        )
        return web.json_response({"accepted": True, "echo": body}, status=202)

    mock_app.router.add_get("/api/status", get_status)
    mock_app.router.add_post("/api/action", post_action)

    mock_runner = web.AppRunner(mock_app)
    await mock_runner.setup()
    mock_site = web.TCPSite(mock_runner, "127.0.0.1", mock_port)
    await mock_site.start()

    cfg_dir = tempfile.mkdtemp(prefix="ha-cmd-rest-")
    try:
        with open(f"{cfg_dir}/configuration.yaml", "w") as f:
            f.write(
                f"""homeassistant:
command_line:
  - sensor:
      name: CPU Temp Mock
      command: 'echo "{{\\"temp\\": 42.5, \\"unit\\": \\"C\\"}}"'
      value_template: "{{{{ value_json.temp }}}}"
      json_attributes:
        - unit
      unit_of_measurement: "°C"
      scan_interval: 60
  - sensor:
      name: Failing Command
      command: "exit 1"
      scan_interval: 60
  - binary_sensor:
      name: Service Up
      command: "echo UP"
      payload_on: "UP"
      payload_off: "DOWN"
      scan_interval: 60
rest:
  - resource: http://127.0.0.1:{mock_port}/api/status
    scan_interval: 60
    sensor:
      - name: REST Temp
        value_template: "{{{{ value_json.metrics.temp }}}}"
        json_attributes_path: "$.metrics"
        json_attributes:
          - humidity
        unit_of_measurement: "°C"
    binary_sensor:
      - name: REST Active
        value_template: "{{{{ value_json.active }}}}"
rest_command:
  send_alert:
    url: http://127.0.0.1:{mock_port}/api/action
    method: POST
    headers:
      Authorization: "Bearer test-secret"
    content_type: "application/json"
    payload: '{{"level": "{{{{ level }}}}", "msg": "{{{{ msg }}}}"}}'
"""
            )

        hass = await bootstrap.async_setup_hass(runner.RuntimeConfig(config_dir=cfg_dir))
        await hass.async_start()
        await hass.async_block_till_done()

        watched = [
            "sensor.cpu_temp_mock",
            "sensor.failing_command",
            "binary_sensor.service_up",
            "sensor.rest_temp",
            "binary_sensor.rest_active",
        ]
        initial_states = {eid: serialize_state(hass.states.get(eid)) for eid in watched}

        rest_cmd_response = await hass.services.async_call(
            "rest_command",
            "send_alert",
            {"level": "warn", "msg": "high temp"},
            blocking=True,
            return_response=True,
        )

        # Trigger REST failure and update entity
        fail_rest = True
        await hass.services.async_call(
            "homeassistant",
            "update_entity",
            {"entity_id": ["sensor.rest_temp", "binary_sensor.rest_active"]},
            blocking=True,
        )
        await hass.async_block_till_done()
        after_rest_500 = {
            "sensor.rest_temp": serialize_state(hass.states.get("sensor.rest_temp")),
            "binary_sensor.rest_active": serialize_state(hass.states.get("binary_sensor.rest_active")),
        }

        await hass.async_stop()
        out = {
            "ha_version": "2026.11.2",
            "initial_states": initial_states,
            "rest_command_response": rest_cmd_response,
            "mock_server_received": received_commands,
            "after_rest_500": after_rest_500,
        }
        print(json.dumps(out, indent=2, ensure_ascii=False))
    finally:
        await mock_runner.cleanup()
        shutil.rmtree(cfg_dir, ignore_errors=True)


asyncio.run(main())
