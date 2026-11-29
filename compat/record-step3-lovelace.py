#!/usr/bin/env python3
"""Record real HA 2026.11.2 behavior for Step 3 sub-step 2 (Lovelace & /local):
- lovelace/info, lovelace/config (default & named url_path, missing -> config_not_found)
- lovelace/config/save, lovelace/config/delete
- lovelace/dashboards/list, create, update, delete (.storage/lovelace_dashboards + lovelace.<id>)
- lovelace/resources, lovelace/resources/create, update, delete (.storage/lovelace_resources)
- /local/<file> serving from www/ (txt, js, subdir, 404, path traversal, headers)

Usage (inside ghcr.io/home-assistant/home-assistant:2026.11.2):
  docker run --rm -i --entrypoint python3 ghcr.io/home-assistant/home-assistant:2026.11.2 - \
    < compat/record-step3-lovelace.py > compat/fixtures/step3/lovelace-local.json
"""

import asyncio
import json
import logging
import os
import shutil
import socket
import tempfile
from typing import Any

import aiohttp
from homeassistant import bootstrap, runner


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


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
    cfg_dir = tempfile.mkdtemp(prefix="ha-lovelace-")
    try:
        os.makedirs(f"{cfg_dir}/www/sub", exist_ok=True)
        with open(f"{cfg_dir}/www/hello.txt", "w") as f:
            f.write("hello from www\n")
        with open(f"{cfg_dir}/www/sub/card.js", "w") as f:
            f.write("export const version = 1;\n")

        with open(f"{cfg_dir}/configuration.yaml", "w") as f:
            f.write(
                f"""homeassistant:
http:
  server_host: 127.0.0.1
  server_port: {port}
lovelace:
"""
            )

        hass = await bootstrap.async_setup_hass(runner.RuntimeConfig(config_dir=cfg_dir))
        await hass.async_start()

        user = await hass.auth.async_create_user("Recorder", group_ids=["system-admin"])
        rt = await hass.auth.async_create_refresh_token(user, "recorder")
        access_token = hass.auth.async_create_access_token(rt)

        ws_results: list[dict[str, Any]] = []
        http_results: list[dict[str, Any]] = []

        async with aiohttp.ClientSession() as session:
            # 1. Test /local/* HTTP serving
            for path in (
                "/local/hello.txt",
                "/local/sub/card.js",
                "/local/missing.txt",
                "/local/../configuration.yaml",
            ):
                async with session.get(f"http://127.0.0.1:{port}{path}") as resp:
                    http_results.append(
                        {
                            "path": path,
                            "status": resp.status,
                            "content_type": resp.headers.get("Content-Type"),
                            "cache_control": resp.headers.get("Cache-Control"),
                            "body": await resp.text(),
                        }
                    )

            # 2. Test Lovelace WS commands
            async with session.ws_connect(
                f"http://127.0.0.1:{port}/api/websocket"
            ) as ws:
                auth_req = await ws.receive_json()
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

                await call("lovelace_info_initial", {"type": "lovelace/info"})
                await call("lovelace_config_missing_default", {"type": "lovelace/config"})
                await call(
                    "lovelace_config_save_default",
                    {
                        "type": "lovelace/config/save",
                        "config": {
                            "title": "Home",
                            "views": [
                                {
                                    "title": "Overview",
                                    "path": "default_view",
                                    "cards": [
                                        {"type": "markdown", "content": "Hello"}
                                    ],
                                }
                            ],
                        },
                    },
                )
                await call("lovelace_config_get_default", {"type": "lovelace/config"})
                await call("lovelace_dashboards_list_empty", {"type": "lovelace/dashboards/list"})

                dash = await call(
                    "lovelace_dashboards_create",
                    {
                        "type": "lovelace/dashboards/create",
                        "url_path": "custom-panel",
                        "title": "Custom Panel",
                        "icon": "mdi:view-dashboard",
                        "show_in_sidebar": True,
                        "require_admin": False,
                    },
                )
                dash_id = dash["result"]["id"]

                await call("lovelace_dashboards_list_one", {"type": "lovelace/dashboards/list"})
                await call(
                    "lovelace_dashboards_update",
                    {
                        "type": "lovelace/dashboards/update",
                        "dashboard_id": dash_id,
                        "title": "Custom Panel Updated",
                        "require_admin": True,
                    },
                )
                await call(
                    "lovelace_config_save_custom",
                    {
                        "type": "lovelace/config/save",
                        "url_path": "custom-panel",
                        "config": {
                            "views": [{"title": "Custom", "cards": []}],
                        },
                    },
                )
                await call(
                    "lovelace_config_get_custom",
                    {"type": "lovelace/config", "url_path": "custom-panel"},
                )

                await call("lovelace_resources_list_empty", {"type": "lovelace/resources"})
                res_item = await call(
                    "lovelace_resources_create",
                    {
                        "type": "lovelace/resources/create",
                        "res_type": "module",
                        "url": "/local/sub/card.js",
                    },
                )
                res_id = res_item["result"]["id"]
                await call("lovelace_resources_list_one", {"type": "lovelace/resources"})
                await call(
                    "lovelace_resources_update",
                    {
                        "type": "lovelace/resources/update",
                        "resource_id": res_id,
                        "res_type": "module",
                        "url": "/local/sub/card.js?v=2",
                    },
                )

                # Snapshot .storage files before deletes
                storage_files = {}
                for fname in sorted(os.listdir(f"{cfg_dir}/.storage")):
                    if fname.startswith("lovelace"):
                        with open(f"{cfg_dir}/.storage/{fname}") as f:
                            storage_files[fname] = json.load(f)

                await call(
                    "lovelace_resources_delete",
                    {"type": "lovelace/resources/delete", "resource_id": res_id},
                )
                await call(
                    "lovelace_config_delete_custom",
                    {"type": "lovelace/config/delete", "url_path": "custom-panel"},
                )
                await call(
                    "lovelace_dashboards_delete",
                    {"type": "lovelace/dashboards/delete", "dashboard_id": dash_id},
                )

        await hass.async_stop()
        out = {
            "ha_version": "2026.11.2",
            "local_http": http_results,
            "lovelace_ws": ws_results,
            "storage_files": storage_files,
        }
        print(json.dumps(out, indent=2, ensure_ascii=False))
    finally:
        shutil.rmtree(cfg_dir, ignore_errors=True)


asyncio.run(main())
