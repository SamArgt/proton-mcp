import assert from "node:assert/strict";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

for (let connection = 0; connection < 2; connection++) {
  const client = new Client({ name: "integration", version: "1" });
  await client.connect(
    new StreamableHTTPClientTransport(new URL(process.argv[2]), {
      requestInit: {
        headers: { Authorization: "Bearer " + process.env.TEST_TOKEN },
      },
    }),
  );
  try {
    const { tools } = await client.listTools();
    assert.equal(tools.length, 13);
    assert(tools.every((tool) => tool.outputSchema?.type === "object"));
    const call = (name, args = {}) =>
      client.callTool({ name, arguments: args });
    const [folders, search] = await Promise.all([
      call("mail_list_folders"),
      call("mail_search", {
        folder_role: "inbox",
        subject: "SDK fixture",
        sender: "ROBOT@",
      }),
    ]);
    assert(folders.structuredContent.folders.some((f) => f.name === "INBOX"));
    const hit = search.structuredContent.messages[0];
    assert.equal(hit.has_attachments, true);
    assert.equal(typeof hit.unread, "boolean");
    assert.equal(typeof hit.starred, "boolean");
    assert.deepEqual(JSON.parse(search.content[0].text), search.structuredContent);
    const { message_ref } = hit;
    const parts = await call("mail_list_attachments", { message_ref });
    const { part_ref } = parts.structuredContent.attachments[0];
    const file = await call("mail_get_attachment", { part_ref, link_only: true });
    assert(file.content.some((item) => item.type === "resource_link"));
    assert(!file.content.some((item) => item.type === "resource"));
    assert(JSON.stringify(file).length < 8192);
    const resource = await client.readResource({
      uri: file.structuredContent.uri,
    });
    const bytes = Buffer.from(resource.contents[0].blob, "base64");
    const pattern = Buffer.from(Array.from({ length: 256 }, (_, i) => i));
    assert(bytes.equals(Buffer.concat(Array(4096).fill(pattern))));
    const invalid = await call("mail_read", { message_ref: "invalid" });
    assert(invalid.isError);
    assert.equal(invalid.structuredContent.code, "invalid_reference");
    const badPage = await call("mail_search", { limit: 0 });
    assert(badPage.isError);
    assert.equal(badPage.structuredContent.field, "limit");
  } finally {
    await client.close();
  }
}
console.log(
  "Passed TypeScript SDK discovery, parallel tools, resources, errors and reconnect",
);
