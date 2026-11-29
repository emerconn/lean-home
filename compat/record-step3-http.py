#!/usr/bin/env python3
"""Record real HA 2026.11.2 behavior for Step 3 sub-step 1 (HTTP proxy & IP ban):
- .storage/http format (HTTPConfigStore v3.1)
- forwarded_middleware (use_x_forwarded_for, trusted_proxies, X-Forwarded-For/Proto/Host)
- ban_middleware & login_attempts_threshold / ip_bans.yaml format

Usage (inside ghcr.io/home-assistant/home-assistant:2026.11.2):
  docker run --rm -i --entrypoint python3 ghcr.io/home-assistant/home-assistant:2026.11.2 - \
    < compat/record-step3-http.py > compat/fixtures/step3/http-proxy.json
"""

import asyncio
import json
import logging
import os
import shutil
import tempfile
from ipaddress import ip_network
from typing import Any

import aiohttp
from aiohttp import web
from homeassistant import bootstrap, core, runner
from homeassistant.components.http.ban import (
    process_success_login,
    process_wrong_login,
    setup_bans,
)
from homeassistant.components.http.config import HTTPConfigStore
from homeassistant.components.http.forwarded import async_setup_forwarded
from homeassistant.helpers.http import KEY_HASS


async def record_storage_format(hass: core.HomeAssistant, cfg_dir: str) -> dict[str, Any]:
    """Record .storage/http format when migrated from YAML and promoted."""
    store = HTTPConfigStore(hass)
    await store.async_migrate_yaml(
        {
            "use_x_forwarded_for": True,
            "trusted_proxies": ["127.0.0.1", "172.16.0.0/12", "::1"],
            "ip_ban_enabled": True,
            "login_attempts_threshold": 3,
        }
    )
    with open(f"{cfg_dir}/.storage/http") as f:
        after_migrate = json.load(f)

    await store.async_promote_pending()
    with open(f"{cfg_dir}/.storage/http") as f:
        after_promote = json.load(f)

    return {
        "after_migrate_yaml": after_migrate,
        "after_promote_pending": after_promote,
    }


async def run_forwarded_cases(
    use_x_forwarded_for: bool,
    trusted_proxies_strs: list[str],
    cases: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Spin up an aiohttp app with HA's real forwarded_middleware and probe it."""
    trusted_proxies = [ip_network(p) for p in trusted_proxies_strs]
    app = web.Application()
    async_setup_forwarded(app, use_x_forwarded_for, trusted_proxies)

    async def echo_handler(request: web.Request) -> web.Response:
        return web.json_response(
            {
                "remote": request.remote,
                "scheme": request.scheme,
                "host": request.host,
            }
        )

    app.router.add_get("/probe", echo_handler)
    runner_app = web.AppRunner(app)
    await runner_app.setup()
    site = web.TCPSite(runner_app, "127.0.0.1", 0)
    await site.start()
    port = site._server.sockets[0].getsockname()[1]

    results = []
    try:
        async with aiohttp.ClientSession() as session:
            for case in cases:
                headers = case.get("headers", [])
                async with session.get(
                    f"http://127.0.0.1:{port}/probe", headers=headers
                ) as resp:
                    text = await resp.text()
                    body = None
                    try:
                        body = json.loads(text)
                    except Exception:
                        body = text
                    results.append(
                        {
                            "name": case["name"],
                            "headers": headers,
                            "status": resp.status,
                            "body": body,
                        }
                    )
    finally:
        await runner_app.cleanup()
    return results


async def record_ban_and_proxy_integration(
    hass: core.HomeAssistant, cfg_dir: str
) -> dict[str, Any]:
    """Test forwarded_middleware + ban_middleware + login_attempts_threshold together."""
    app = web.Application()
    app[KEY_HASS] = hass
    async_setup_forwarded(app, True, [ip_network("127.0.0.1")])
    setup_bans(hass, app, 2)

    async def login_handler(request: web.Request) -> web.Response:
        action = request.query.get("action", "fail")
        if action == "ok":
            process_success_login(request)
            return web.json_response({"ok": True, "remote": request.remote})
        await process_wrong_login(request)
        return web.json_response(
            {"ok": False, "remote": request.remote}, status=401
        )

    app.router.add_post("/login", login_handler)
    runner_app = web.AppRunner(app)
    await runner_app.setup()
    site = web.TCPSite(runner_app, "127.0.0.1", 0)
    await site.start()
    port = site._server.sockets[0].getsockname()[1]

    steps = []
    async with aiohttp.ClientSession() as session:
        sequence = [
            ("ip_a_fail_1", "198.51.100.10", "fail"),
            ("ip_a_success_resets", "198.51.100.10", "ok"),
            ("ip_a_fail_again_1", "198.51.100.10", "fail"),
            ("ip_a_fail_again_2_bans", "198.51.100.10", "fail"),
            ("ip_a_after_ban", "198.51.100.10", "ok"),
            ("ip_b_not_banned", "198.51.100.20", "ok"),
        ]
        for label, xff, action in sequence:
            async with session.post(
                f"http://127.0.0.1:{port}/login?action={action}",
                headers={"X-Forwarded-For": xff},
            ) as resp:
                text = await resp.text()
                steps.append(
                    {
                        "step": label,
                        "x_forwarded_for": xff,
                        "action": action,
                        "status": resp.status,
                        "body": text,
                    }
                )

    await runner_app.cleanup()
    ip_bans_yaml = ""
    if os.path.exists(f"{cfg_dir}/ip_bans.yaml"):
        with open(f"{cfg_dir}/ip_bans.yaml") as f:
            ip_bans_yaml = f.read()

    return {
        "login_attempts_threshold": 2,
        "steps": steps,
        "ip_bans_yaml": ip_bans_yaml,
    }


async def main():
    logging.disable(logging.CRITICAL)

    cfg_dir = tempfile.mkdtemp(prefix="ha-http-")
    try:
        with open(f"{cfg_dir}/configuration.yaml", "w") as f:
            f.write("homeassistant:\n")
        hass = await bootstrap.async_setup_hass(runner.RuntimeConfig(config_dir=cfg_dir))

        storage = await record_storage_format(hass, cfg_dir)

        disabled_cases = await run_forwarded_cases(
            False,
            ["127.0.0.1"],
            [
                {"name": "no_xff_when_disabled", "headers": []},
                {"name": "xff_when_disabled", "headers": [("X-Forwarded-For", "203.0.113.5")]},
            ],
        )

        untrusted_peer_cases = await run_forwarded_cases(
            True,
            ["10.0.0.0/8"],
            [
                {"name": "xff_from_untrusted_peer", "headers": [("X-Forwarded-For", "203.0.113.5")]},
                {"name": "no_xff_from_untrusted_peer", "headers": []},
            ],
        )

        trusted_cases = await run_forwarded_cases(
            True,
            ["127.0.0.1", "10.0.0.0/8", "172.16.0.0/12"],
            [
                {"name": "no_xff", "headers": []},
                {"name": "single_xff", "headers": [("X-Forwarded-For", "203.0.113.195")]},
                {
                    "name": "multi_hop_rightmost_untrusted",
                    "headers": [("X-Forwarded-For", "203.0.113.195, 198.51.100.1, 10.0.0.5")],
                },
                {
                    "name": "all_trusted_picks_leftmost",
                    "headers": [("X-Forwarded-For", "10.1.2.3, 172.16.0.5, 127.0.0.1")],
                },
                {
                    "name": "multiple_xff_headers",
                    "headers": [
                        ("X-Forwarded-For", "203.0.113.195"),
                        ("X-Forwarded-For", "10.0.0.2"),
                    ],
                },
                {"name": "invalid_xff_ip", "headers": [("X-Forwarded-For", "not-an-ip")]},
                {
                    "name": "proto_single_value",
                    "headers": [
                        ("X-Forwarded-For", "203.0.113.195, 10.0.0.2"),
                        ("X-Forwarded-Proto", "https"),
                    ],
                },
                {
                    "name": "proto_matching_hops",
                    "headers": [
                        ("X-Forwarded-For", "203.0.113.195, 10.0.0.2"),
                        ("X-Forwarded-Proto", "https, http"),
                    ],
                },
                {
                    "name": "proto_mismatched_count",
                    "headers": [
                        ("X-Forwarded-For", "203.0.113.195, 198.51.100.1, 10.0.0.2"),
                        ("X-Forwarded-Proto", "https, http"),
                    ],
                },
                {
                    "name": "proto_empty_item",
                    "headers": [
                        ("X-Forwarded-For", "203.0.113.195, 10.0.0.2"),
                        ("X-Forwarded-Proto", "https, "),
                    ],
                },
                {
                    "name": "host_single_and_multi",
                    "headers": [
                        ("X-Forwarded-For", "203.0.113.195"),
                        ("X-Forwarded-Host", "ha.example.com, internal.local"),
                    ],
                },
                {
                    "name": "host_empty",
                    "headers": [
                        ("X-Forwarded-For", "203.0.113.195"),
                        ("X-Forwarded-Host", ""),
                    ],
                },
            ],
        )

        ban_integration = await record_ban_and_proxy_integration(hass, cfg_dir)
        await hass.async_stop()
    finally:
        shutil.rmtree(cfg_dir, ignore_errors=True)

    out = {
        "ha_version": "2026.11.2",
        "storage_http": storage,
        "forwarded": {
            "use_x_forwarded_for_false": disabled_cases,
            "untrusted_peer": untrusted_peer_cases,
            "trusted_peer": trusted_cases,
        },
        "ban_and_proxy": ban_integration,
    }
    print(json.dumps(out, indent=2, ensure_ascii=False))


asyncio.run(main())
