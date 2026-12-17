#!/usr/bin/env node
// 青签内置浏览器 MCP 服务器（stdio）：CDP 透明通道，零网站逻辑。
// 协议细节见 ../内置浏览器智能体接管.md，安装指南见 ./README.md。
const CDP = process.env.QINGQIAN_CDP || 'http://127.0.0.1:9223';
const VERSION = '1.0.0';

let ws = null;
let seq = 0;
const pending = new Map();
const events = [];
let evtSeq = 0;

function rawSend(method, params, sessionId) {
  const id = ++seq;
  return new Promise((resolve) => {
    pending.set(id, resolve);
    ws.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
  });
}

function waitOpen(ws0) {
  return new Promise((res, rej) => {
    if (ws0.readyState === 1) return res();
    ws0.onopen = res;
    ws0.onerror = rej;
  });
}

async function ensureCdp() {
  if (ws && ws.readyState === 1) return;
  const ver = await (await fetch(`${CDP}/json/version`)).json();
  const w = new WebSocket(ver.webSocketDebuggerUrl);
  await waitOpen(w);
  w.addEventListener('message', (e) => {
    const m = JSON.parse(e.data);
    if (m.id && pending.has(m.id)) {
      pending.get(m.id)(m);
      pending.delete(m.id);
    } else if (m.method) {
      events.push({ seq: ++evtSeq, method: m.method, params: m.params });
      if (events.length > 2000) events.splice(0, events.length - 2000);
    }
  });
  w.addEventListener('close', () => {
    if (ws === w) ws = null;
  });
  ws = w;
  await rawSend('Target.setAutoAttach', { autoAttach: true, flatten: true });
  const list = await (await fetch(`${CDP}/json/list`)).json();
  for (const t of list.filter((x) => x.type === 'page')) {
    try {
      await rawSend('Target.attachToTarget', { targetId: t.id, flatten: true });
    } catch {}
  }
}

async function cdp(method, params, sessionId) {
  await ensureCdp();
  const r = await rawSend(method, params, sessionId);
  if (r.error) throw new Error(JSON.stringify(r.error));
  return r.result ?? null;
}

const TOOLS = [
  {
    name: 'qingqian_targets',
    description:
      '列出青签内置浏览器（127.0.0.1:9223）的全部页面 target，含 id/title/url/webSocketDebuggerUrl。青签未运行时返回连接错误提示。',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'qingqian_cdp',
    description:
      '向青签内置浏览器透传任意一条 CDP 指令（任意域：Target/Page/Runtime/Network/DOM/Input/Debugger/Emulation/Storage/Fetch…完全读写）。' +
      '浏览器级指令（如 Target.createTarget）不传 sessionId；页面级指令传 sessionId（来自 qingqian_events 的 Target.attachedToEvent）。' +
      '会话跨导航存活；Network 事件在 qingqian_events 里读，响应体用 Network.getResponseBody。',
    inputSchema: {
      type: 'object',
      required: ['method'],
      properties: {
        method: { type: 'string', description: 'CDP 方法名，如 Runtime.evaluate / Target.createTarget / Network.getResponseBody' },
        params: { type: 'object', description: '指令参数' },
        sessionId: { type: 'string', description: '页面会话 id（页面级指令必填）' },
      },
    },
  },
  {
    name: 'qingqian_events',
    description:
      '读取青签浏览器的事件流（Network.requestWillBeSent / Target.attachedToEvent / console 等所有已启用域的事件），' +
      '按时间顺序返回并带游标；用 after 续读。Target.attachedToEvent 的 params.sessionId 是页面级指令的会话号。',
    inputSchema: {
      type: 'object',
      properties: {
        after: { type: 'number', description: '上次读到的 seq，从它之后续读；不传从头' },
        limit: { type: 'number', description: '最多返回多少条（默认 200）' },
      },
    },
  },
];

async function callTool(name, args) {
  if (name === 'qingqian_targets') {
    try {
      return await (await fetch(`${CDP}/json/list`)).json();
    } catch (e) {
      throw new Error(`青签内置浏览器不可达（9223）：${e.message}——青签未运行或未更新到带 CDP 端口的版本`);
    }
  }
  if (name === 'qingqian_cdp') {
    const { method, params, sessionId } = args;
    if (!method) throw new Error('method 必填');
    try {
      return await cdp(method, params ?? {}, sessionId);
    } catch (e) {
      throw new Error(`CDP 指令失败：${e.message}`);
    }
  }
  if (name === 'qingqian_events') {
    const after = Number(args.after) || 0;
    const limit = Number(args.limit) || 200;
    const slice = events.filter((e) => e.seq > after).slice(0, limit);
    const next = slice.length ? slice[slice.length - 1].seq : after;
    return { events: slice, cursor: next, buffered: events.length };
  }
  throw new Error(`未知工具: ${name}`);
}

const SERVER_INFO = { name: 'qingqian-browser', version: VERSION };

function reply(id, result) {
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, result }) + '\n');
}
function replyErr(id, code, message) {
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, error: { code, message } }) + '\n');
}

let buf = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  buf += chunk;
  let i;
  while ((i = buf.indexOf('\n')) >= 0) {
    const line = buf.slice(0, i).trim();
    buf = buf.slice(i + 1);
    if (!line) continue;
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      continue;
    }
    handleMessage(msg).catch((e) => {
      if (msg.id != null) replyErr(msg.id, -32603, String(e.message ?? e));
    });
  }
});
process.stdin.on('end', () => process.exit(0));

async function handleMessage(msg) {
  const { id, method, params } = msg;
  if (method === 'initialize') {
    reply(id, {
      protocolVersion: params?.protocolVersion ?? '2024-11-05',
      capabilities: { tools: {} },
      serverInfo: SERVER_INFO,
    });
  } else if (method.startsWith('notifications/')) {
  } else if (method === 'ping') {
    reply(id, {});
  } else if (method === 'tools/list') {
    reply(id, { tools: TOOLS });
  } else if (method === 'tools/call') {
    try {
      const out = await callTool(params.name, params.arguments ?? {});
      reply(id, { content: [{ type: 'text', text: JSON.stringify(out) }] });
    } catch (e) {
      reply(id, { content: [{ type: 'text', text: String(e.message ?? e) }], isError: true });
    }
  } else if (id != null) {
    replyErr(id, -32601, `method 未实现: ${method}`);
  }
}
