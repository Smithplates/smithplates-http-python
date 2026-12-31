"""Check positional client calls, multipart names and FastAPI document defaults."""

import asyncio
import importlib
import sys
from inspect import signature
from typing import get_type_hints
from unittest.mock import AsyncMock

from fastapi import FastAPI
from fastapi.testclient import TestClient
from generated.example.catalog.apis.items_api_base import ItemsApiServiceProtocol
from generated.example.catalog.app_factory import configure_services
from generated.example.catalog.app_services import ApiServices
from generated.example.catalog.client.items_client import ItemsApiClient
from generated.example.catalog.client.items_sync_client import ItemsApiClient as SyncItemsApiClient
from generated.example.level import Level
from generated.example.update_input import UpdateInput

transport = importlib.import_module(sys.argv[1])
base = "https://example.test"


def respond(request):
    if request.method == "POST":
        assert str(request.url) == base + "/upload?file=notes.txt"
        assert b'name="data"; filename="notes.txt"' in request.content
    elif request.url.path.startswith("/items/"):
        assert str(request.url) == base + "/items/a/b%20c/meta/n%2Fm"
    else:
        assert str(request.url) == base + "/files/a%2Fb%20c/meta/n%2Fm"
    return transport.Response(204)


async def check_async():
    async with transport.AsyncClient(transport=transport.MockTransport(respond)) as http:
        client = ItemsApiClient(http, base)
        await client.read_tree("n/m", "a/b c")
        await client.read_file("a/b c", "n/m")
        await client.upload("notes.txt", b"hello")


for cls in (ItemsApiClient, SyncItemsApiClient, ItemsApiServiceProtocol):
    assert list(signature(cls.read_tree).parameters) == ["self", "name", "folder"]
    assert list(signature(cls.read_file).parameters) == ["self", "folder", "name"]
    assert get_type_hints(cls.upload)["file_name"] is str

asyncio.run(check_async())
with transport.Client(transport=transport.MockTransport(respond)) as http:
    client = SyncItemsApiClient(http, base)
    client.read_tree("n/m", "a/b c")
    client.read_file("a/b c", "n/m")
    client.upload("notes.txt", b"hello")

app = FastAPI()
service = AsyncMock()
service.update.return_value = service.reset.return_value = None
configure_services(app, ApiServices(items_api=service))
with TestClient(app) as server:
    expected = {"count": 0, "limit": 7, "level": Level.LOW, "size": 2, "offset": None}
    assert UpdateInput.model_validate({}).model_dump() == expected
    for options in ({}, {"json": {}}):
        assert server.post("/update", **options).status_code == 204
        update = service.update.await_args.kwargs["update_input"]
        assert update.model_dump() == expected
        assert update.level is Level.LOW
    assert server.post("/update", json={"count": None}).status_code == 422
    assert server.post("/update", content=b"null", headers={"content-type": "application/json"}).status_code == 422
    assert service.update.await_count == 2
    for options in ({}, {"json": {}}, {"json": {"count": None}}):
        assert server.post("/reset", **options).status_code == 422
    service.reset.assert_not_awaited()
    assert server.post("/reset", json={"count": 3}).status_code == 204
    assert service.reset.await_args.kwargs["reset_input"].count == 3
