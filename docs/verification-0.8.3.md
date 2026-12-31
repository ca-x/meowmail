# 妙邮 v0.8.3 实测记录

## QQ 邮箱双栈连接回退

测试网络中，QQ 邮箱的一个 IPv6 地址无响应，DNS 返回顺序会变化。旧版按顺序连接，首个地址可能耗尽 12 秒连接时限。v0.8.3 在首个地址未响应时，间隔 250 毫秒尝试下一地址，第二次优先尝试另一 IP 协议族。保留 12 秒总时限和原有 TLS 证书校验。

| QQ 邮箱端点 | 旧版 TCP 连接 | 新版 TCP 连接 |
| --- | --- | --- |
| imap.qq.com:993 | 12 秒超时 | 37 毫秒 |
| smtp.qq.com:465 | 39 毫秒 | 290 毫秒 |
| pop.qq.com:995 | 12 秒超时 | 293 毫秒 |

以上为各自独立解析 DNS 的单次结果，不是性能基准。另将无响应的地址固定排在首位，新版约 401 毫秒完成 IMAP TLS 握手并收到 QQ 服务器的 `* OK` 欢迎语。未使用真实账号登录或收发邮件。

## v0.8.2 历史验证

两次发版前测试发现并修复了问题：v0.8.0 的 Gmail XOAUTH2 握手超时、v0.8.1 的多账户同时收信锁冲突。这两版的安装包和镜像发布均已取消。下文保留初次性能测试所用版本号；两次修复不改变索引或列表查询。

## 三个账户并发收信

对同一组本机 TLS 测试邮箱（IMAP、POP3、JMAP）分别执行手动与自动同步。每轮从空数据库开始。v0.8.1 的 SQLite WAL 事务先查 UID 再尝试写入，遇到其他账户先提交时返回 `database is locked`（5 / 517）。v0.8.2 仅在每封邮件落库时用 `BEGIN IMMEDIATE` 先取得写入权再查 UID，网络请求仍并行。

| 用例 | v0.8.1 | v0.8.2 |
| --- | --- | --- |
| 并发手动刷新，每账户取 50 封 | 500 / 200 / 500，第三轮才收齐 | 200 / 200 / 200，首轮 150 封，之后两轮各新增 0 封 |
| 启用自动同步，每账户 241 封 | 89.7 秒收齐 723 封 | 30.2 秒收齐 723 封 |
| POP3 RETR / JMAP 下载次数 | 242 / 243 | 241 / 241 |

计时从配置完成至三个账户均有同步时间、未读数达到 723 为止，**包括等待后台调度**。这是两轮重试被消除，并非网络带宽提升。IMAP 分两批收取（200 + 41）。关闭邮件服务、重启妙邮后按正文与附件联合筛选，逐字节核对附件：

```text
auto sync, elapsed 30.2s {'unread': 723, 'pending': 0}
imap messages: 241 2nd sync new: 0
pop3 messages: 241 2nd sync new: 0
jmap messages: 241 2nd sync new: 0
offline after restart: inbox 723 full text + attachment filter 3 attachments read byte-exact 3/3
```

回归用例 `cargo test --locked --test attachment_api concurrent_inbox_writes`：并发写入 10 个 UID 再重放，旧实现报错（5），新实现首轮全部新增、重放时均未新增。

## 6 万封邮件：列表和搜索

在同一台 Linux 主机，用 v0.7.6 建库，备份后交给 v0.8.0 自动迁移。两边均为 Rust 开发构建，使用同一组模拟邮件：一个用户、一个账户、五组循环的中文主题，每封正文附加 1,700 个空格，每 10,000 封有一封只在正文中包含“冬日咖啡”。这是一组稀疏筛选用例，不代表所有邮件的分布。

登录后经回环 HTTP 连接请求 `GET /api/v1/messages?folder=INBOX&limit=120`，依次追加下列参数。每项请求 15 次，舍弃前 2 次，取其余 13 次的中位耗时。**不包括远端收信或首次建索引的时间**。

| 请求 | v0.7.6 | v0.8.0 | 返回封数（旧 → 新） |
| --- | ---: | ---: | ---: |
| 收件箱首页 | 10.74 ms | 6.86 ms | 120 → 120 |
| `starred=true` | 133.86 ms | 3.72 ms | 39 → 39 |
| `unread=true` | 124.20 ms | 6.60 ms | 83 → 83 |
| `hasAttachment=true` | 86.37 ms | 3.04 ms | 26 → 26 |
| 指定 `accountId` 并筛星标 | 116.46 ms | 3.95 ms | 39 → 39 |
| `q=冬日咖啡` | 154.56 ms | 2.26 ms | 0 → 6 |

前五项两版最后一次响应的 SHA-256 前 10 位逐项相同：`0da921d220`、`79b91bbfe3`、`f5fc2301cd`、`ea9c3136d9`、`79b91bbfe3`。最后一项新版增加了正文命中，不能当成同结果的性能对比。SQLite 主文件在这组数据上从约 207 MiB 增至 331 MiB；升级前请备份整个数据目录（含 `vault.key`）并为首次索引重建预留空间和时间。

**瓶颈定位**：旧版按时间遍历收件箱再筛星标，实际只有 39 条命中。以下单条 SQL 使用 Python `sqlite3` 只读连接，预热 4 次后取 31 次中位数，两版返回的有序行完全一致。

```sql
SELECT id, subject, received_at FROM messages
WHERE user_id = ? AND folder = 'INBOX' AND is_starred = 1
ORDER BY received_at DESC, rowid DESC LIMIT 120;
```

```text
v0.7.6 SEARCH messages USING INDEX idx_messages_user_folder_time  37.009722 ms
v0.8.0 SEARCH messages USING INDEX idx_starred                     0.025773 ms
identical, speedup: 1436.0
```

这里的 1,436 倍仅指上述热缓存 SQL，**星标 HTTP 接口约快 36 倍**，不是整机提速 1,436 倍。

## 断外网、重启、恢复连接

v0.8.2 隔离测试实例用临时 CA 信任本机 TLS 邮件服务，未改生产包的信任设置。每个协议取信两次，停止邮件服务后搜索、阅读并反复修改已读和星标，重启妙邮，再恢复邮件服务。等待后台重试并回拉验证。以下为运行输出节选：

```text
imap sync newly stored [1, 0]
pop3 sync newly stored [1, 0]
jmap sync newly stored [1, 0]
local full text hits: 3
read+starred 3/3, pending after offline: 2
read+starred 3/3, pending after restart: 2
read+starred 3/3, pending after reconnect: 0
remote round trip + POP local flags preserved
SMTP DATA received 827 bytes; Bcc absent
IMAP UID STORE 42 +FLAGS.SILENT (\Seen)
IMAP UID STORE 42 +FLAGS.SILENT (\Flagged)
JMAP Email/set
```

- 本地指妙邮主机的硬盘。邮件服务断开时，浏览器仍需能访问妙邮主机。开启账户自动同步后同步整个 **INBOX**，不是所有远端文件夹。
- 回写只覆盖已读和星标。POP3 标记只存本地，所以三封邮件对应两条待回写记录。发送、删除不会在后台自动重放。
- Exchange 指 Microsoft Graph 的 Exchange Online，不含本地 EWS。JMAP 发信走 SMTP。[完整协议边界](../README.md#收发范围)。

## Google / Microsoft 授权：测试替身与真实服务的区别

1. 测试实例生成 Google、Microsoft 的授权地址，使用 PKCE S256；取消后返回 303，同一 state 再次使用返回 403。
2. 在 v0.8.2 **独立测试副本**中把令牌、用户资料、邮件端点改为本机 TLS 测试服务，使用虚拟账户。测试服务校验 PKCE、刷新令牌轮换、Gmail IMAP / SMTP 的 XOAUTH2、Graph 分页、原始邮件下载、标记 PATCH 与 `sendMail` 请求。未使用真实服务商账号，不能证明云端配置、租户策略或投递成功。
3. 旧握手未先消费 IMAP 的 `* OK` 欢迎消息，等不到 SASL 交换结束。修复后，隐式 TLS 仅读取一次欢迎消息，STARTTLS 不重复读取；收到 `* BYE` 会在发出认证前退出。回归测试在 `src/mail/imap.rs`。

```text
gmail mock OAuth callback/reuse [303, 403]
gmail newly stored [1, 0]
gmail submission OK
exchange mock OAuth callback/reuse [303, 403]
exchange newly stored [2, 0]
exchange submission OK
offline flags queued 3
pending after service restart and replay: 0
3/3 flags verified after remote pull; rotated tokens survive restart
simulated Gmail and Graph PASS
```

## 浏览器与自动化检查

Chromium 访问真实 API：登录、列表从 120 封加载至 240 封、查询并查看正文、从邮件创建带截止日的待办并勾选、查看日历、识别 iCloud、打开测试 PST 并按纯文本显示脚本样例。1440 px 桌面和 390 px 手机视口未出现横向溢出。PST 为只读预览，不导入邮箱或附件。

- Rust：`cargo test --locked` 83 项通过；`cargo fmt`、`cargo clippy --locked --all-targets --all-features -- -D warnings` 通过。
- Web：Vitest 与多组 Rust 编译同时运行时有 3 项超时；按文件串行重跑 6 个文件、58 项全部通过；TypeScript 检查与生产构建通过。npm audit 报告 0 个已知漏洞，627 个包通过注册表签名验证。

| 收件箱 | 添加账户 |
| --- | --- |
| ![桌面收件箱](assets/screenshots/workspace.png) | ![添加邮箱](assets/screenshots/accounts.png) |
| ![正文全文检索](assets/screenshots/search.png) | ![PST 预览](assets/screenshots/pst-preview.png) |
| ![待办](assets/screenshots/tasks.png) | ![日历](assets/screenshots/calendar.png) |
| ![手机收件箱](assets/screenshots/mobile-inbox.png) | ![手机阅读](assets/screenshots/mobile-reader.png) |
