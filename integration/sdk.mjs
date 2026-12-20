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
    assert.equal((await client.listTools()).tools.length, 13);
    const call = (name, args = {}) =>
      client.callTool({ name, arguments: args });
    const [folders, search] = await Promise.all([
      call("mail_list_folders"),
      call("mail_search", { subject: "SDK fixture" }),
    ]);
    assert(folders.structuredContent.folders.some((f) => f.name === "INBOX"));
    const { message_ref } = search.structuredContent.messages[0];
    const parts = await call("mail_list_attachments", { message_ref });
    const { part_ref } = parts.structuredContent.attachments[0];
    const file = await call("mail_get_attachment", { part_ref });
    const resource = await client.readResource({
      uri: file.structuredContent.uri,
    });
    const bytes = Buffer.from(resource.contents[0].blob, "base64");
    const pattern = Buffer.from(Array.from({ length: 256 }, (_, i) => i));
    assert(bytes.equals(Buffer.concat(Array(4096).fill(pattern))));
    assert((await call("mail_read", { message_ref: "invalid" })).isError);
  } finally {
    await client.close();
  }
}
console.log(
  "Passed TypeScript SDK discovery, parallel tools, resources, errors and reconnect",
);
