"""Disposable Keycloak realm. All credentials, hostnames and identities are synthetic."""

import asyncio
import base64
import hashlib
import html
import json
import re
import secrets
import ssl
import time
from urllib.parse import parse_qs, urlsplit

import httpx
from fixture import certificate, container, docker, eventually
from prepare import KEYCLOAK

RESOURCE = "https://mail.example.test/mcp"
REDIRECT = "http://127.0.0.1:8000/callback"
SCOPES = ["mail.read", "mail.write", "mail.read_state", "mail.send"]


def realm():
    audience = {
        "name": "audience",
        "protocol": "openid-connect",
        "protocolMapper": "oidc-audience-mapper",
        "config": {"included.custom.audience": RESOURCE, "access.token.claim": "true"},
    }
    return {
        "realm": "test",
        "enabled": True,
        "sslRequired": "all",
        "users": [
            {
                "username": user,
                "enabled": True,
                "email": f"{user}@example.test",
                "emailVerified": True,
                "firstName": user,
                "lastName": "Test",
                "credentials": [{"type": "password", "value": "synthetic", "temporary": False}],
            }
            for user in ["alice", "bob"]
        ],
        "clientScopes": [
            {
                "name": s,
                "protocol": "openid-connect",
                "attributes": {"include.in.token.scope": "true"},
            }
            for s in SCOPES
        ],
        "clients": [
            {
                "clientId": name,
                "publicClient": True,
                "standardFlowEnabled": True,
                "redirectUris": [REDIRECT],
                "protocol": "openid-connect",
                "optionalClientScopes": SCOPES,
                "attributes": {
                    "pkce.code.challenge.method": "S256",
                    "access.token.lifespan": "2" if name == "short" else "300",
                },
                "protocolMappers": [
                    {
                        "name": "sub",
                        "protocol": "openid-connect",
                        "protocolMapper": "oidc-sub-mapper",
                        "config": {"access.token.claim": "true"},
                    }
                ]
                + ([audience] if name != "other" else []),
            }
            for name in ["mcp", "other", "short"]
        ],
    }


def grant(http, metadata, scopes, user="alice", client="mcp"):
    http.cookies.clear()
    verifier = secrets.token_urlsafe(48)
    challenge = (
        base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")
    )
    state = secrets.token_hex()
    page = http.get(
        metadata["authorization_endpoint"],
        params={
            "client_id": client,
            "redirect_uri": REDIRECT,
            "response_type": "code",
            "state": state,
            "scope": " ".join(scopes),
            "code_challenge_method": "S256",
            "code_challenge": challenge,
        },
    )
    page.raise_for_status()
    action = html.unescape(re.search(r'<form[^>]*action="([^"]+)"', page.text)[1])
    assert action.startswith(metadata["issuer"] + "/")
    login = http.post(action, data={"username": user, "password": "synthetic"})
    assert login.status_code == 302 and login.headers["location"].startswith(REDIRECT + "?")
    params = parse_qs(urlsplit(login.headers["location"]).query)
    assert params["state"] == [state]
    reply = http.post(
        metadata["token_endpoint"],
        data={
            "client_id": client,
            "grant_type": "authorization_code",
            "code": params["code"][0],
            "code_verifier": verifier,
            "redirect_uri": REDIRECT,
        },
    )
    reply.raise_for_status()
    return reply.json()


async def oauth(root, ports, stack, subscribe):
    fixture = root / "issuer"
    fixture.mkdir()
    certificate(fixture)
    (fixture / "test-realm.json").write_text(json.dumps(realm()))
    with container(
        fixture,
        KEYCLOAK,
        [8443],
        "start-dev",
        "--import-realm",
        "--http-enabled=false",
        "--https-certificate-file=/fixture/cert.pem",
        "--https-certificate-key-file=/fixture/key.pem",
        options=(
            "-v",
            f"{fixture}/test-realm.json:/opt/keycloak/data/import/test-realm.json:ro",
            "-e",
            "KC_BOOTSTRAP_ADMIN_USERNAME=admin",
            "-e",
            "KC_BOOTSTRAP_ADMIN_PASSWORD=synthetic",
        ),
    ) as (name, published):
        base = f"https://127.0.0.1:{published[0]}"
        issuer = base + "/realms/test"
        with httpx.Client(
            verify=ssl.create_default_context(cafile=str(fixture / "cert.pem")), trust_env=False
        ) as http:

            def discover():
                try:
                    r = http.get(issuer + "/.well-known/openid-configuration")
                    return r.is_success and r.json()
                except httpx.TransportError:
                    return False

            metadata = eventually(discover, 90)
            assert metadata["issuer"] == issuer
            full = grant(http, metadata, SCOPES)
            payload = full["access_token"].split(".")[1]
            subject = json.loads(base64.urlsafe_b64decode(payload + "==="))["sub"]
            async with stack(
                root, ports, token=full["access_token"], TEST_ISSUER=issuer, TEST_SUBJECT=subject
            ) as (call, client, control, info, _):
                url = info["url"]
                assert http.get(
                    url.replace("/mcp", "/.well-known/oauth-protected-resource/mcp")
                ).json()["authorization_servers"] == [issuer]
                assert len((await client.list_tools()).tools) == 13
                assert (await call("list_folders"))["folders"]
                assert control(subscribe(info, full["access_token"]))["type"] == "verification"

                def tools(tok, expected=200):
                    r = http.post(
                        url,
                        headers={
                            "Authorization": "Bearer " + tok,
                            "Accept": "application/json, text/event-stream",
                        },
                        json={"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
                    )
                    assert r.status_code == expected, r.status_code
                    if expected == 200:
                        return {t["name"] for t in r.json()["result"]["tools"]}

                short = grant(http, metadata, SCOPES, client="short")["access_token"]
                assert len(tools(short)) == 13
                for scope, count in [
                    (None, 6),
                    ("mail.send", 7),
                    ("mail.read_state", 7),
                    ("mail.write", 11),
                ]:
                    granted = ["mail.read"] + ([scope] if scope else [])
                    names = tools(grant(http, metadata, granted)["access_token"])
                    assert len(names) == count and ("mail_send" in names) == (scope == "mail.send")
                tools(grant(http, metadata, ["mail.send"])["access_token"], 403)
                tools(grant(http, metadata, SCOPES, user="bob")["access_token"], 403)
                tools(grant(http, metadata, SCOPES, client="other")["access_token"], 401)
                admin = http.post(
                    base + "/realms/master/protocol/openid-connect/token",
                    data={
                        "grant_type": "password",
                        "client_id": "admin-cli",
                        "username": "admin",
                        "password": "synthetic",
                    },
                ).json()["access_token"]
                headers = {"Authorization": "Bearer " + admin}
                api = base + "/admin/realms/test"
                rid = http.get(api, headers=headers).json()["id"]
                http.post(
                    api + "/components",
                    headers=headers,
                    json={
                        "name": "rotate",
                        "parentId": rid,
                        "providerId": "rsa-generated",
                        "providerType": "org.keycloak.keys.KeyProvider",
                        "config": {
                            "priority": ["200"],
                            "enabled": ["true"],
                            "active": ["true"],
                            "algorithm": ["RS256"],
                        },
                    },
                ).raise_for_status()
                await asyncio.sleep(1.1)
                refreshed = http.post(
                    metadata["token_endpoint"],
                    data={
                        "grant_type": "refresh_token",
                        "client_id": "mcp",
                        "refresh_token": full["refresh_token"],
                    },
                ).json()["access_token"]
                assert refreshed.split(".")[0] != full["access_token"].split(".")[0]
                assert len(tools(refreshed)) == 13
                eventually(
                    lambda: (
                        time.time()
                        > json.loads(base64.urlsafe_b64decode(short.split(".")[1] + "==="))["exp"]
                        + 1
                    ),
                    timeout=6,
                )
                tools(short, 401)
                docker("stop", "-t", "1", name)
                assert len(tools(refreshed)) == 13
                docker("start", name)
                eventually(discover, 90)
            async with stack(
                root,
                ports,
                token=refreshed,
                TEST_ISSUER=issuer,
                TEST_SUBJECT=subject,
                TEST_READ_ONLY="1",
            ) as (_, client, _, _, _):
                assert len((await client.list_tools()).tools) == 6
                print(
                    "Passed PKCE, scope matrix, owner, audience, key rotation, refresh and issuer outage"
                )
