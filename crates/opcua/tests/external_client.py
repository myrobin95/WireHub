import asyncio
import sys

from asyncua import Client, ua
from asyncua.ua.uaerrors import BadNotWritable


class DataChanges:
    def __init__(self):
        self.values = asyncio.Queue()

    def datachange_notification(self, node, value, details):
        self.values.put_nowait(value)


async def check(endpoint, namespace):
    async with Client(endpoint, timeout=5) as client:
        ns = await client.get_namespace_index(namespace)
        children = await client.nodes.objects.get_children()
        assert client.get_node(f"ns={ns};s=project") in children

        tag = client.get_node(f"ns={ns};s=tag/rw")
        parameters = ua.ReadParameters(
            TimestampsToReturn=ua.TimestampsToReturn.Both,
            NodesToRead=[ua.ReadValueId(NodeId=tag.nodeid, AttributeId=ua.AttributeIds.Value)],
        )
        (sample,) = await client.uaclient.read(parameters)
        assert sample.Value.Value in (41, 73)
        assert sample.StatusCode.is_good()
        assert sample.SourceTimestamp is not None and sample.ServerTimestamp is not None

        try:
            await tag.write_value(ua.Variant(99, ua.VariantType.Int32))
        except BadNotWritable:
            pass
        else:
            raise AssertionError("anonymous write was accepted")

        changes = DataChanges()
        subscription = await client.create_subscription(100, changes)
        try:
            await subscription.subscribe_data_change(tag)
            values = set()
            while len(values) < 2:
                values.add(await changes.values.get())
            assert values == {41, 73}
        finally:
            await subscription.delete()

    print("asyncua: browse, read, timestamps, write denial and data changes verified")


async def main():
    await asyncio.wait_for(check(*sys.argv[1:]), timeout=15)


if __name__ == "__main__":
    asyncio.run(main())
