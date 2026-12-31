# 妙邮 / Meowmail

妙邮（Meowmail）是一个自托管、多用户、多邮件账户的 Web 邮件客户端。后端使用 Rust、Axum、SeaORM 与 SQLite，前端使用 React 19 与 Vite。生产构建会把完整 Web 资源嵌入 Rust 可执行文件，运行时无需 Node.js 或独立静态文件服务器。

`0.8.3` 支持多种收信协议、Google / Microsoft 邮箱授权、PST 只读预览和收件箱本地全文检索。邮件可以转为待办，在日历上查看截止日。[查看实测、截图与限制](docs/verification-0.8.3.md)。

**从旧版升级前**：停服备份整个数据目录和外置密钥（如有）。首次启动会为已有邮件建立 SQLite FTS5 索引，期间可能需要较长时间和额外磁盘空间。回退时需同时恢复旧版程序和升级前的备份。原 IMAP 账户不会自动开启全量同步。

## 界面预览

### PC 端

登录：

![妙邮 PC 登录界面](docs/assets/screenshots/login.png)

三栏工作区：

![妙邮 PC 三栏工作区](docs/assets/screenshots/workspace.png)

设置中心：

![妙邮 PC 设置界面](docs/assets/screenshots/settings.png)

### 移动端

<table>
  <tr>
    <th>登录</th>
    <th>收件箱</th>
    <th>设置</th>
  </tr>
  <tr>
    <td><img src="docs/assets/screenshots/mobile-login.png" width="240" alt="妙邮移动端登录界面"></td>
    <td><img src="docs/assets/screenshots/mobile-inbox.png" width="240" alt="妙邮移动端收件箱界面"></td>
    <td><img src="docs/assets/screenshots/mobile-settings.png" width="240" alt="妙邮移动端设置界面"></td>
  </tr>
</table>

## 核心能力

- 多用户：管理员与普通用户的邮件账户、邮件、通知设置和清理规则相互隔离
- 多邮件账户：IMAP、POP3、JMAP、Gmail、Exchange Online；可设置默认账户并切换或跨账户搜索
- 手动配置的 IMAP、POP3 和配套 SMTP 可独立使用直连、HTTP CONNECT 或 SOCKS5 代理，并支持代理认证
- 本地账号、OIDC 或混合登录；无管理员时可让首位 OIDC 用户自动成为管理员
- 可选个人 PIN 应用锁；PIN 只用于登录后的锁定/解锁，不是主登录凭据
- 用户头像、用户名、昵称及个人设置；支持验证当前密码后修改本地登录密码，并在改密后撤销全部登录会话；每个邮件账户可绑定独立的发件昵称与邮件签名
- 阅读、发信和回复偏好，包括预览/列表模式、列表密度、会话模式、纯文本阅读、默认写信字体、邮件签名及主题前缀语言
- 联系人管理、拼音及中英文首字母检索、写信收件人自动完成、草稿箱、富文本写信和定时发送
- 可按用户启用 OpenAI Responses / Chat、Claude Messages 与 Gemini Generate Content；支持自定义兼容端点、HTTP / SOCKS5 代理、邮件翻译和写信润色，关闭后不显示 AI 功能
- AI 自动标注支持自定义标签、按邮箱生效的规则、手动或自动应用、JSON 导出和受限 HTTPS 网络订阅
- CalDAV 账户发现与同步、日历月视图和按日事件列表；个人待办可关联原邮件，未完成的有期任务显示在日历中
- 推广邮件可依据标准群发邮件头聚合显示，不使用宽泛关键词隐藏邮件
- 邮件详情展示附件名称、类型与大小，并使用 `@file-viewer/web-full` 在桌面端和移动端预览常见文件；HTML 邮件阅读区跟随应用明暗主题
- 每位用户可生成独立 MCP token，让 AI 在用户隔离范围内阅读邮件、创建/发送新邮件与回复；MCP 删除权限默认关闭
- 加密配置导入/导出，可选择资料、邮件账户、通知、邮件保留与清理规则、邮件偏好及邮件签名
- 管理员可选择“仅我的配置”或“所有用户”；普通用户只能操作自己的配置
- 服务器删除邮件后可保留本地副本；支持按账户、发件人、主题、正文与邮件年龄自动清理
- 手动同步默认收取最近 50 封，可选择全部或最近 1–10000 封；自动同步按账户单独开启
- 新邮件自定义命令通知和 HTTP POST Webhook，支持 `{account}`、`{sender}`、`{subject}` 等模板
- 中文 / English；支持 Astryx Neutral、Stone、Butter、Matcha、Chocolate、Gothic、Y2K 七种视觉主题，并可独立选择跟随系统、浅色或深色模式
- 桌面三栏、平板双栏和移动端列表/详情布局
- 单文件二进制、Docker amd64/arm64 镜像与自动化发布

### 收发范围

| 账户 | 收件箱 | 发送 | 已读 / 星标 |
| --- | --- | --- | --- |
| IMAP、Google 授权的 Gmail | UID + FLAGS，按需拉取缺失正文与附件 | SMTP | 可回写 |
| POP3 | TLS 或 STLS，按 UIDL 去重，不执行 DELE | SMTP | 仅本地 |
| JMAP | HTTPS Basic，`/.well-known/jmap`，会话、API、下载地址须同源 | 同凭据的 SMTP，不支持 JMAP Submission | Email/set |
| Microsoft 个人账户、Exchange Online | Microsoft Graph | Graph sendMail | Graph PATCH |

同步对象是 **INBOX**，不是所有远端文件夹的双向镜像。已发送保存妙邮发出的副本。服务器永久删除、重新抓取附件和收信自动规则限 IMAP 路径。Exchange 不包含本地 EWS / ActiveSync。JMAP 和 OAuth 账户需要直连。服务商仍需允许相应协议与权限。

**打开 PST**：在邮件侧栏选择归档图标。浏览器会把 `.pst` 文件传给自己的妙邮主机，在内存中只读解析，支持按发件人、主题和正文筛选，不写入邮箱。单文件上限 128 MiB，预览最多 2,000 封、16 MiB 文本；不导入附件。请仅打开可信文件，并为反向代理设置适当的请求体上限。

## 快速启动

要求：Rust 1.101.0、Node.js 26.4、npm 12.0.1。

### 本地账号模式

```bash
export MEOWMAIL_AUTH_MODE=local
export MEOWMAIL_BOOTSTRAP_ADMIN_USERNAME=admin
export MEOWMAIL_BOOTSTRAP_ADMIN_PASSWORD='请换成足够长的随机密码'
npm --prefix web ci --ignore-scripts
make dev
```

浏览器打开 `http://127.0.0.1:5173/login`。Vite 会把 `/api` 请求代理到监听 `0.0.0.0:8080` 的 Rust 后端。

生产单文件构建：

```bash
make build
MEOWMAIL_AUTH_MODE=local \
MEOWMAIL_BOOTSTRAP_ADMIN_USERNAME=admin \
MEOWMAIL_BOOTSTRAP_ADMIN_PASSWORD='请换成足够长的随机密码' \
./target/release/meowmail
```

打开 `http://127.0.0.1:8080/login`。

### OIDC 模式

```bash
export MEOWMAIL_AUTH_MODE=oidc
export MEOWMAIL_OIDC_ISSUER='https://id.example.com'
export MEOWMAIL_OIDC_CLIENT_ID='meowmail'
export MEOWMAIL_OIDC_CLIENT_SECRET='provider-client-secret'
export MEOWMAIL_OIDC_REDIRECT_URL='https://mail.example.com/api/v1/auth/oidc/callback'
export MEOWMAIL_OIDC_FIRST_USER_ADMIN=true
./target/release/meowmail
```

OIDC 使用 Authorization Code、PKCE、state 与 nonce，并校验 ID Token 的 issuer、audience、签名和有效期。`MEOWMAIL_OIDC_SCOPES` 默认是 `openid profile email`。混合模式将 `MEOWMAIL_AUTH_MODE` 设置为 `hybrid`，同时配置本地管理员与 OIDC 即可。

如果启用本地登录，首次启动必须同时设置 `MEOWMAIL_BOOTSTRAP_ADMIN_USERNAME` 和 `MEOWMAIL_BOOTSTRAP_ADMIN_PASSWORD`。环境变量只负责创建初始管理员，不会覆盖已有用户的密码。

## Docker

正式版本同时发布 `linux/amd64` 与 `linux/arm64` 镜像：

```bash
docker pull ghcr.io/ca-x/meowmail:0.8.3
docker pull czyt/meowmail:0.8.3
```

正式 tag 会生成 `v0.8.3`、`0.8.3`、`0.8`、`latest` 和 `sha-<commit>` 标签。下面以 GHCR 为例：

```bash
docker volume create meowmail-data
docker run --detach \
  --name meowmail \
  --restart unless-stopped \
  --publish 8080:8080 \
  --env MEOWMAIL_AUTH_MODE=local \
  --env MEOWMAIL_BOOTSTRAP_ADMIN_USERNAME=admin \
  --env MEOWMAIL_BOOTSTRAP_ADMIN_PASSWORD='请换成足够长的随机密码' \
  --volume meowmail-data:/data \
  ghcr.io/ca-x/meowmail:0.8.3
```

本地构建可把最后一个镜像名换成 `meowmail:local`：

```bash
docker build --tag meowmail:local .
```

通用 Docker 镜像以非 root 用户 `10001:10001` 运行，持久数据写入 `/data`。建议在 Meowmail 前放置提供 HTTPS 的反向代理；HTTPS 环境下登录 Cookie 会根据 `X-Forwarded-Proto: https` 设置 `Secure`。

## 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `MEOWMAIL_BIND` | `0.0.0.0:8080` | 监听地址 |
| `MEOWMAIL_DATA_DIR` | `data` | SQLite 与凭据密钥目录 |
| `MEOWMAIL_AUTH_MODE` | `local` | `local`、`oidc` 或 `hybrid` |
| `MEOWMAIL_BOOTSTRAP_ADMIN_USERNAME` | 无 | 首次创建本地管理员的用户名 |
| `MEOWMAIL_BOOTSTRAP_ADMIN_PASSWORD` | 无 | 首次创建本地管理员的密码，至少 8 个字符 |
| `MEOWMAIL_VAULT_KEY` | 无 | 可选的固定凭据加密密钥；省略时生成 `vault.key` |
| `MEOWMAIL_OIDC_ISSUER` | 无 | OIDC issuer，生产环境必须是 HTTPS |
| `MEOWMAIL_OIDC_CLIENT_ID` | 无 | OIDC Client ID |
| `MEOWMAIL_OIDC_CLIENT_SECRET` | 无 | OIDC Client Secret；公共客户端可省略 |
| `MEOWMAIL_OIDC_REDIRECT_URL` | 无 | 完整回调 URL |
| `MEOWMAIL_OIDC_SCOPES` | `openid profile email` | 空格分隔的 scopes，必须包含 `openid` |
| `MEOWMAIL_OIDC_FIRST_USER_ADMIN` | `true` | 无管理员时是否把首位 OIDC 用户设为管理员 |

懒猫微服版本会自动使用 `LAZYCAT_AUTH_OIDC_ISSUER_URI`、`LAZYCAT_AUTH_OIDC_CLIENT_ID`、`LAZYCAT_AUTH_OIDC_CLIENT_SECRET` 与 `LAZYCAT_APP_DOMAIN` 作为回退配置，并仅启用 OIDC 登录。

## 邮件账户与代理

### 通过 Google / Microsoft 授权邮箱

这是已登录用户的**邮箱授权**，与妙邮自身的 OIDC 登录分开。管理员需创建 Web OAuth 客户端，登记完全匹配的回调地址，把以下变量传给服务端再重启。只需配置使用的提供商，密钥不要放进前端或版本库。

```dotenv
MEOWMAIL_MAIL_REDIRECT_URL=https://mail.example.com/api/v1/mail-oauth/callback
MEOWMAIL_GOOGLE_CLIENT_ID=
MEOWMAIL_GOOGLE_CLIENT_SECRET=
MEOWMAIL_MICROSOFT_CLIENT_ID=
MEOWMAIL_MICROSOFT_CLIENT_SECRET=
```

- Google：启用 Gmail API，配置 `https://mail.google.com/` 权限与同意屏幕；测试阶段将使用者加入测试用户。收发使用 XOAUTH2。
- Microsoft：应用需支持目标账户类型，授予委托权限 `offline_access User.Read Mail.ReadWrite Mail.Send`，部分组织需要管理员同意。连接测试只验证收信权限，不会试发邮件。
- 进入“添加邮件账户”，选择 Google 或 Microsoft，在同一浏览器完成授权。已绑定同一地址和同一授权类型时会更新授权。手动密码账户不能直接切换协议。回调使用 PKCE 和一次性 state，10 分钟内有效；重启后未完成的授权需重新发起。

### 手动配置

输入邮箱地址可匹配常用服务商，包括 126、Yeah、iCloud、Yahoo、Fastmail、Zoho；也可选择预设或手填主机。请确认服务商支持所选协议并按其要求生成应用专用密码：

- Gmail：IMAP `imap.gmail.com:993` TLS；SMTP `smtp.gmail.com:465` TLS 或 `587` STARTTLS。不能使用 Google 账户密码；请开启两步验证后，在 [Google 应用专用密码](https://myaccount.google.com/apppasswords) 页面生成密码并填入妙邮。也可使用上面的 Google 授权。
- Outlook：优先使用 Microsoft 授权。仅在服务商允许密码认证时手动配置 IMAP `outlook.office365.com:993` TLS；SMTP `smtp.office365.com:587` STARTTLS
- QQ 邮箱：IMAP `imap.qq.com:993` TLS；SMTP `smtp.qq.com:465` TLS（服务商也支持 `587`）
- 163 网易：IMAP `imap.163.com:993` TLS；SMTP `smtp.163.com:465` TLS
- 腾讯企业邮：IMAP `imap.exmail.qq.com:993` TLS；SMTP `smtp.exmail.qq.com:465` TLS
- 阿里企业邮：IMAP `imap.qiye.aliyun.com:993` TLS；SMTP `smtp.qiye.aliyun.com:465` TLS
- 自定义：只接受 TLS 或 STARTTLS，不会通过明文连接发送凭据

手动 IMAP / POP3 账户可以选择：

- `direct`：直接连接邮件服务器
- `http`：通过 HTTP `CONNECT` 建立 TCP 隧道，可选 Basic 代理认证
- `socks5`：通过 SOCKS5 建立隧道，可选用户名/密码认证

同一邮件账户的收件与 SMTP 使用同一套代理设置，不同账户互不影响。

## 邮件保留与自动清理

个人设置中可以选择：服务器上不存在的邮件是否继续保留本地副本。自动收信规则支持“满足全部条件”或“满足任一条件”，可组合以下条件：

- 指定邮件账户
- 发件人、发件域、收件人、抄送人或收件人/抄送人
- 主题、正文或附件名
- 邮件大小、收信时间或邮件天数
- 是否包含附件

每条规则可以执行删除本地副本、从服务器删除、标记已读/未读、添加/取消星标、转发或自动回复，并可选择匹配后停止执行后续规则。只有明确选择“从服务器删除”时，Meowmail 才会使用邮件 UID 删除服务器副本。

### 离线阅读和同步

- **本地**指运行妙邮的主机及其 SQLite 数据目录。主机与邮件服务商断开连接时，浏览器仍须能访问妙邮。可阅读和搜索已同步的主题、发件人、摘要、纯文本正文及查看已缓存附件。未缓存附件和远程图片不保证可用。搜索框按字面量匹配，一两个字的短词走子串检索。
- 账户中勾选“自动同步整个收件箱”后，后台通常每 5 分钟检查一次该账户，首次会回填历史邮件并保留本地副本，不对历史回填执行自动回复、转发或批量清理。关闭时仍可点“同步”按个人设置收取。
- Web 端先在同一个事务中保存已读、星标和待同步记录。断网时可继续标记，重启不丢失；恢复后后台通常每 30 秒尝试回写，即使没有开启自动收信。多次修改同一封邮件只保留最后的目标值。POP3 和本地已发送邮件不会入队。**发送、删除不进入此重试队列**。
- 选择邮件详情的待办按钮，可用主题创建关联任务；也可在侧栏打开待办，独立填写标题和截止日。任务仅属于当前用户，不传给 CalDAV；原邮件删除后任务仍保留。

## 新邮件通知

在“设置 → 通知”中可同时配置命令和 HTTP 地址。仅新同步写入 SQLite 的邮件触发通知；通知失败不会导致邮件同步失败。

| 占位符 | 内容 |
| --- | --- |
| `{account}` | 邮件账户显示名 |
| `{email}` | 当前邮件账户地址 |
| `{sender}` | 发件人显示名 |
| `{sender_email}` | 发件人邮箱地址 |
| `{subject}` | 邮件主题 |
| `{preview}` | 邮件摘要 |
| `{message}` | 已渲染的消息模板，仅命令参数可用 |

消息模板示例：

```text
[{account}] {sender}: {subject}
```

命令模板示例：

```text
/usr/bin/notify-send "{account}" "{message}"
```

安全边界：可执行文件必须是固定绝对路径且不能包含占位符；参数解析后才替换邮件字段；程序直接执行 argv、不调用 shell；Webhook 必须是固定的 `http://` 或 `https://` 地址，不允许 URL 凭据和模板，也不会跟随重定向。

Webhook 使用 `POST` JSON：

```json
{
  "message": "[Work] Alice: Project update",
  "account": "Work",
  "email": "me@example.com",
  "sender": "Alice",
  "senderEmail": "alice@example.com",
  "subject": "Project update",
  "preview": "The latest status is..."
}
```

## MCP：让 AI 安全接入邮件

每位用户可以在“设置 → 安全 → MCP 访问”生成自己的 bearer token。MCP 地址固定为当前实例的 `/mcp`，例如：

```text
https://mail.example.com/mcp
```

支持 MCP Streamable HTTP / JSON-RPC，协议版本为 `2025-03-26`。AI 客户端需要把 token 放在请求头中：

```http
Authorization: Bearer mmcp_...
```

通用远程 MCP 配置示例（不同客户端的字段名可能略有差异）：

```json
{
  "mcpServers": {
    "meowmail": {
      "type": "http",
      "url": "https://mail.example.com/mcp",
      "headers": {
        "Authorization": "Bearer mmcp_..."
      }
    }
  }
}
```

可用工具：

- `list_mail_accounts`：列出当前用户的邮件账户，最多返回 100 个
- `search_emails`：按账户、文件夹、关键词、未读、星标和附件状态检索本地缓存，最多返回 50 封
- `read_email`：读取一封邮件的纯文本正文
- `create_email_draft`：创建新邮件草稿，不会立即发送
- `create_reply_draft`：优先使用 `Reply-To`，并保留 `In-Reply-To` / `References` 线程头，不会立即发送
- `list_email_drafts`：列出最多 20 个 MCP 草稿及其发送状态
- `send_email_draft`：原子占用草稿后，通过所属账户的 SMTP 或 Microsoft Graph 发送；成功后移除草稿
- `delete_email`：从 IMAP 服务器和本地缓存永久删除邮件；仅在用户显式开启 MCP 删除权限后提供

安全边界：token 只在生成响应中显示一次，响应带 `Cache-Control: no-store`，SQLite 仅保存随机密钥的 SHA-256 摘要；重新生成会立即废止旧 token；token 不会进入配置导入/导出；所有查询和操作都使用 token 对应的用户 ID 强制隔离；邮件正文会标记为不可信数据并限制返回大小；每个 token 每分钟最多请求 120 次。认证与同源检查会在解析 JSON-RPC 请求体之前完成，并在请求体读取完成后再次校验 token；请求体读取有大小和时间限制。普通 MCP 客户端可以不发送 `Origin`，浏览器请求的 HTTP(S) `Origin` 必须与 `Host` 完全同源。客户端若发送 `MCP-Protocol-Version`，当前只接受 `2025-03-26`。不要通过 URL 查询参数传递 token。

为避免重复发送，草稿只允许从 `draft` 状态原子切换到 `sending` 一次。SMTP 结果不确定时会保留为 `ambiguous`，AI 再次调用发送会被拒绝，需要用户检查实际投递情况；服务在发送期间异常退出时，重启后也会把遗留的 `sending` 草稿保守地标记为 `ambiguous`。成功投递但草稿清理失败时会返回 `sent: true` 与 `draftRemoved: false`，同样不会建议重试发送。

永久删除前会重新确认 token 的当前删除权限，检查缓存邮件的 IMAP `UIDVALIDITY` 与服务器当前邮箱一致，并确认目标 UID 仍存在；任一条件不满足都会拒绝删除并保留本地副本。升级前缓存的邮件需要重新同步以记录 `UIDVALIDITY`，必要时可暂时选择“全部收取”完成完整回填。

## 配置导入与导出

归档使用用户提供的口令，经 Argon2id 派生密钥后用 XChaCha20-Poly1305 加密。导出时可以独立选择：

- 资料与头像
- 邮件账户、代理与邮件凭据
- 推送设置
- 邮件保留选项与自动清理规则
- 阅读、发信和回复偏好、邮件签名及邮件账户身份
- AI 提供方、标签、自动标注规则与网络订阅
- CalDAV 账户配置

管理员默认导出“仅我的配置”，也可以明确选择“所有用户”。全用户归档包含恢复账号所需的角色、密码/PIN 哈希及 OIDC issuer/subject，但不包含明文登录密码、OIDC Token、Client Secret 或会话。普通用户无法创建或导入全用户归档。

## 安全与备份

- 用户密码和 PIN 使用 Argon2id 哈希；邮箱与代理密码使用 XChaCha20-Poly1305 加密
- MCP token 使用 256 位随机密钥，只保存摘要；删除邮件权限默认关闭并在每次调用时由服务端校验，永久删除还要求 IMAP UIDVALIDITY 匹配
- 会话保存在服务端内存，Cookie 为 HttpOnly、SameSite=Lax；服务重启后需要重新登录
- 所有写 API 使用 CSRF token，登录失败有节流限制
- HTML 邮件在后端清洗后放入 sandboxed iframe，默认阻止远程图片
- API 有请求体大小限制、安全响应头与泛化的外部服务错误
- SQLite 使用 WAL、外键和 busy timeout

0.3.0 的依赖审计与已知不可达 advisory 说明见 [docs/security-audit-0.3.0.md](docs/security-audit-0.3.0.md)。

停止容器或进程后备份完整数据目录：

```text
data/
├── meowmail.sqlite3
└── vault.key       # 未设置 MEOWMAIL_VAULT_KEY 时
```

如果设置了 `MEOWMAIL_VAULT_KEY`，数据目录中会保存 `vault.salt`，恢复时还必须提供原来的环境变量值。无论采用哪种方式，只备份 SQLite 都不足以恢复邮件账户凭据。

## 开发与验证

```bash
make dev       # Rust API + Vite 开发服务器
make web       # 锁定依赖并构建 Web 资源
make test      # Rust fmt/clippy/test + Web typecheck/test
make build     # Web + release 嵌入式单文件
make docker    # meowmail:local 镜像
```

完整发布前验证：

```bash
npm --prefix web ci --ignore-scripts
npm --prefix web audit --audit-level=high
npm --prefix web audit signatures
npm --prefix web run typecheck
npm --prefix web run test:ci
npm --prefix web run build
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo build --release --locked
```

推送 `v0.8.3` tag 后：

- `.github/workflows/release.yml` 构建 Linux x86_64/aarch64、Windows x86_64、macOS x86_64/aarch64 压缩包，生成 `SHA256SUMS` 并发布 GitHub Release。
- `.github/workflows/docker.yml` 构建 amd64/arm64 镜像，附带 provenance 与 SBOM，并同时发布到 `ghcr.io/ca-x/meowmail` 与 `czyt/meowmail`。
- Docker 工作流支持用严格的 `refs/tags/<release_tag>` 手动补发已有版本；仓库或组织需要提供 `DOCKERHUB_USERNAME` 与 `DOCKERHUB_TOKEN`。

## License

MIT
