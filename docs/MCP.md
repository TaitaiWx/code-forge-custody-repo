# 接入 IDE / AI agent (MCP)

forged 内置 [JSON-RPC 2.0 MCP](https://modelcontextprotocol.io) server 在
`POST /api/mcp/v1`,任何支持 MCP 的 client(Claude Desktop / Cursor / Continue
/ Cline / Zed / 自写脚本)都能直接调用,让 AI agent 读你的私有代码、提
issue、开 PR 不需要手动复制粘贴。

forged ships a built-in JSON-RPC 2.0 MCP server at `POST /api/mcp/v1`. Any
MCP-aware client (Claude Desktop, Cursor, Continue, Cline, Zed, custom
scripts) can use it to read your private code, file issues, and open PRs
without you copy-pasting context.

---

## 1. 创建 PAT

1. 浏览器打开 forged → 右上角用户名 → `/settings/keys` → Tokens 区域
2. 点 **「+ New token」**,名字写 `mcp-cursor`,scopes 选 `repo`
3. 拷贝出现的 `forge_pat_xxxxxxxx`(只显示一次!)

---

## 2. 配置 client

### Cursor / Cline / Continue

在项目根目录或 `~/.cursor/` 下创建 `.mcp.json`:

```json
{
  "mcpServers": {
    "forged": {
      "transport": "http",
      "url": "http://forged.example.com/api/mcp/v1",
      "headers": {
        "Authorization": "Bearer forge_pat_xxxxxxxx"
      }
    }
  }
}
```

> 自托管在内网时改成你的实际地址,比如 `http://192.168.1.50:8080/api/mcp/v1`。

### Claude Desktop

`~/Library/Application Support/Claude/claude_desktop_config.json`(macOS)
或 `%APPDATA%\Claude\claude_desktop_config.json`(Windows):

```json
{
  "mcpServers": {
    "forged": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-fetch", "http://forged.example.com/api/mcp/v1"],
      "env": {
        "AUTH_HEADER": "Bearer forge_pat_xxxxxxxx"
      }
    }
  }
}
```

### Zed / 通用 stdio bridge

任何支持 MCP HTTP transport 的 client 直接填上面 .mcp.json 即可。
对于只支持 stdio 的 client,用 `mcp-bridge` 转发:

```bash
npm i -g @modelcontextprotocol/inspector
mcp-inspector --transport http --url http://forged.example.com/api/mcp/v1 \
  --header "Authorization: Bearer forge_pat_xxxxxxxx"
```

---

## 3. 可用工具

| 工具名 | 说明 | 写操作? |
|---|---|---|
| `list_repos` | 当前 token 用户能看到的所有仓库 | 否 |
| `get_repo` | `{owner, name}` → 仓库元数据 | 否 |
| `list_branches` | 列分支 | 否 |
| `list_commits` | 列提交(可选 ref + limit) | 否 |
| `read_file` | `{owner, name, ref, path}` → 文件内容 | 否 |
| `list_tree` | 目录树 | 否 |
| `search_code` | FTS5 搜索代码(全站) | 否 |
| `list_issues` | 列 issue | 否 |
| `get_issue` | issue 详情 | 否 |
| `list_prs` | 列 PR | 否 |
| `get_pr` | PR 详情 + diff | 否 |
| `create_issue` | `{owner, name, title, description}` → 新 issue | **是** |
| `comment_issue` | `{owner, name, number, body}` → issue 评论 | **是** |
| `open_pr` | `{owner, name, source, target, title, description}` | **是** |
| `comment_pr` | `{owner, name, number, body}` → PR 评论 | **是** |

写操作都需要 token 持有者对目标仓库有 write 权限。

---

## 4. 用法示例

**Cursor 里直接对话:**

> 帮我看 `acme/billing` 仓库下的 invoice 计算是不是有舍入问题,并提个 issue。

Cursor 会:
1. 调 `search_code(query="invoice rounding")` → 拿到相关文件
2. 调 `read_file(...)` 读真实内容
3. 分析后调 `create_issue(...)` 提交问题描述

**自写脚本调用(curl):**

```bash
curl -X POST http://forged.example.com/api/mcp/v1 \
  -H "Authorization: Bearer forge_pat_xxxxxxxx" \
  -H "Content-Type: application/json" \
  -d '{
    "jsonrpc": "2.0",
    "id": 1,
    "method": "tools/call",
    "params": {
      "name": "search_code",
      "arguments": {"query": "func handleLogin"}
    }
  }'
```

返回:
```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "content": [
      {"type": "text", "text": "Found 3 matches:\n- internal/http/api_auth.go:23 ..."}
    ]
  }
}
```

**列出可用 tool 清单:**

```bash
curl -X POST http://forged.example.com/api/mcp/v1 \
  -H "Authorization: Bearer forge_pat_xxxxxxxx" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

---

## 5. 安全建议

- **MCP token 单独建一个**,不要用日常 PAT。便于审计/吊销。
- token 默认对应**那个用户的全部权限**。如果只想让 agent 读公开仓库,
  用一个普通用户(非 admin)的 token。
- 服务端 `/api/mcp/v1` 路径**已豁免 CSRF**(因为 MCP 客户端不带浏览器
  cookie),但要求 `Authorization: Bearer` header,所以泄漏 token 等同
  泄漏账号 — 立即去 `/settings/keys` 吊销。
- 写操作会出现在 `/admin/system → activity` 里,kind 是 `issue.opened` /
  `pr.opened` 等,actor 字段是 token 持有者。可以审计。

---

## 6. 常见问题

**Q: Cursor 不显示 forged tools?**
A: 看 Cursor 日志(`Help → Toggle Developer Tools → Console`)是否有
`auth failed` / `network unreachable`。常见原因:URL 写错(漏了 `/api/mcp/v1`
后缀)、PAT 过期、防火墙拦了 8080 端口。

**Q: Claude Desktop 报 `command not found: npx`?**
A: 装 Node.js 18+;或者改用 HTTP transport 直接配 url(见 Cursor 段)。

**Q: 我的 forged 在内网,agent 在外网怎么办?**
A: 套个反向代理 + IP 白名单 + token,或用 cloudflared / tailscale
funnel 暴露 `/api/mcp/v1` 一个路径。
