"""Use each transport's own clients, requests and responses in all three modes."""

import asyncio
import importlib
import sys
from importlib.util import find_spec

from generated.example.widget_output import WidgetOutput

library, mode = sys.argv[1:]
transport = importlib.import_module(library)
package = "generated.example.widget_api.client"
base = "https://example.test/"
item = "abc+δ /23"


def respond(request):
    assert request.method == "GET"
    assert str(request.url) == base + "widgets/abc%2B%CE%B4%20%2F23"
    return transport.Response(200, json={"widgetId": item})


async def check_async():
    from generated.example.widget_api.client.widgets_client import WidgetsApiClient

    async with transport.AsyncClient(transport=transport.MockTransport(respond)) as http:
        assert await WidgetsApiClient(http, base).get_widget(item) == WidgetOutput(widgetId=item)


for module in ("widgets_client", "client_registry"):
    assert (find_spec(f"{package}.{module}") is not None) == (mode != "sync")
for module in ("widgets_sync_client", "sync_client_registry"):
    assert (find_spec(f"{package}.{module}") is not None) == (mode != "async")
if mode != "sync":
    asyncio.run(check_async())
if mode != "async":
    from generated.example.widget_api.client.widgets_sync_client import WidgetsApiClient

    with transport.Client(transport=transport.MockTransport(respond)) as http:
        assert WidgetsApiClient(http, base).get_widget(item) == WidgetOutput(widgetId=item)
