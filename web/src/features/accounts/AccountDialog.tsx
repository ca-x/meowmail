import { Banner } from "@astryxdesign/core/Banner"
import { Button } from "@astryxdesign/core/Button"
import { CheckboxInput } from "@astryxdesign/core/CheckboxInput"
import { Dialog, DialogHeader } from "@astryxdesign/core/Dialog"
import { Layout, LayoutContent, LayoutFooter } from "@astryxdesign/core/Layout"
import { TextInput } from "@astryxdesign/core/TextInput"
import { SegmentedControl, SegmentedControlItem } from "@astryxdesign/core/SegmentedControl"
import { configure, detect, type Provider } from "./providers"
import { MailPlus, Server, Trash2 } from "lucide-react"
import { useEffect, useRef, useState, type FormEvent } from "react"

import { api } from "../../app/api"
import type { AccountInput, MailAccount } from "../../app/types"
import { useI18n } from "../../i18n/I18nProvider"
import type { MessageKey } from "../../i18n/messages"
import { useImperativeConfirmDialog } from "../../shared/ui/ImperativeConfirmDialog"
import { AccountIdentityFields, AccountProxySettings, AccountServerSettings } from "./AccountFormFields"
import type { ConnectionTestResponse } from "../../app/types"

interface Props {
  isOpen?: boolean
  account: MailAccount | null
  onClose: () => void
  onSaved: (account: MailAccount) => void
  onDeleted: () => void
}

function emptyInput(): AccountInput {
  return {
    protocol: "imap", autoSync: false,
    displayName: "",
    email: "",
    username: "",
    password: "",
    imap: { host: "", port: 993, security: "tls" },
    smtp: { host: "", port: 465, security: "tls" },
    proxy: { kind: "direct" },
    isDefault: false,
  }
}

function fromAccount(account: MailAccount): AccountInput {
  return {
    protocol: account.protocol ?? "imap", autoSync: account.autoSync ?? false,
    displayName: account.displayName,
    email: account.email,
    username: account.username,
    password: "",
    imap: { ...account.imap },
    smtp: { ...account.smtp },
    proxy: {
      kind: account.proxy.kind,
      host: account.proxy.host || "",
      port: account.proxy.port || undefined,
      username: account.proxy.username || "",
      password: "",
    },
    isDefault: account.isDefault,
  }
}

export function AccountDialog({ isOpen = true, account, onClose, onSaved, onDeleted }: Props) {
  const { t } = useI18n()
  const deleteDialog = useImperativeConfirmDialog()
  const [input, applyInput] = useState<AccountInput>(() => account ? fromAccount(account) : emptyInput())
  const manual = useRef(false)
  const revision = useRef(0)
  const [busy, setBusy] = useState<"save" | "test" | "delete" | "oauth" | null>(null)
  const [message, setMessage] = useState<MessageKey | null>(null)
  const [connectionResult, setConnectionResult] = useState<ConnectionTestResponse | null>(null)

  useEffect(() => {
    if (!isOpen) return
    manual.current = Boolean(account)
    setInput(account ? fromAccount(account) : emptyInput())
  }, [account?.id, isOpen])

  function setInput(next: AccountInput) {
    revision.current++
    setMessage(null)
    setConnectionResult(null)
    applyInput(next)
  }

  function preset(id?: Provider, displayName?: string) {
    manual.current = true
    setInput(configure(input, id, displayName))
  }

  function identity(next: AccountInput) {
    if (next.email !== input.email && !manual.current && input.protocol !== "jmap") {
      const previous = detect(input.email)
      const autoName = configure({ ...input, displayName: "" }, previous).displayName
      setInput(configure({ ...next, displayName: next.displayName === autoName ? "" : next.displayName }, detect(next.email)))
    } else setInput(next)
  }

  function protocol(value: string) {
    manual.current = value === "jmap"
    const next = configure({ ...input, protocol: value as AccountInput["protocol"] }, detect(input.email))
    if (value === "jmap") {
      next.imap = { host: "", port: 443, security: "tls" }
      next.proxy = { kind: "direct" }
    }
    setInput(next)
  }

  async function authorize(provider: "gmail" | "exchange") {
    setBusy("oauth")
    try {
      const { url } = await api.mailOAuth(provider)
      window.location.assign(url)
    } catch {
      setMessage("mailOAuthUnavailable")
      setBusy(null)
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault()
    if (!isComplete || isBusy) return
    if (mailboxChanged && !await deleteDialog.confirm({ title: t("accountReset"), description: account!.email,
      cancelLabel: t("cancel"), actionLabel: t("save"), actionVariant: "destructive" })) return
    setBusy("save")
    setMessage(null)
    try {
      const payload = normalize(input, Boolean(account))
      const saved = account
        ? await api.updateAccount(account.id, payload)
        : await api.createAccount(payload)
      onSaved(saved)
    } catch {
      setMessage("genericError")
    } finally {
      setBusy(null)
    }
  }

  async function testConnection() {
    const attempt = revision.current
    setBusy("test")
    setMessage(null)
    setConnectionResult(null)
    try {
      const result = account && canUseSaved
        ? await api.testSavedAccount(account.id)
        : await api.testAccount(normalize(input, false))
      if (attempt !== revision.current) return
      setConnectionResult(result)
      setMessage(!result.imap || !result.smtp ? "connectionPartial" : input.protocol === "exchange" ? "connectionIncoming" : input.protocol === "imap" ? "connectionOk" : "connectionBoth")
    } catch {
      if (attempt === revision.current) setMessage("genericError")
    } finally {
      setBusy(null)
    }
  }

  async function requestDelete() {
    if (!account) return
    const confirmed = await deleteDialog.confirm({
      title: t("deleteAccountConfirm", { account: account.displayName }),
      description: account.email,
      cancelLabel: t("cancel"),
      actionLabel: t("delete"),
      actionVariant: "destructive",
    })
    if (!confirmed) return
    setBusy("delete")
    try {
      await api.deleteAccount(account.id)
      onDeleted()
    } catch {
      setMessage("genericError")
      setBusy(null)
    }
  }

  const isBusy = Boolean(busy)
  const oauth = input.protocol === "gmail" || input.protocol === "exchange"
  const jmap = input.protocol === "jmap"
  const changed = (a: AccountInput["imap"], b: AccountInput["imap"]) => a.host !== b.host || a.port !== b.port || a.security !== b.security
  const mailboxChanged = account && (input.email !== account.email || input.username !== account.username || changed(input.imap, account.imap))
  const needsPassword = !account || mailboxChanged || changed(input.smtp, account.smtp)
  const proxyChanged = account && (input.proxy.kind !== account.proxy.kind || (input.proxy.kind !== "direct" &&
    (input.proxy.host !== account.proxy.host || input.proxy.port !== account.proxy.port || (input.proxy.username || "") !== (account.proxy.username || ""))))
  const needsProxy = proxyChanged && account?.proxy.hasPassword && input.proxy.kind !== "direct"
  const canUseSaved = !needsPassword && !proxyChanged && !input.password && !input.proxy.password
  const isComplete = isAccountInputComplete(input, !needsPassword) && (!needsProxy || Boolean(input.proxy.password))
  const canTest = canUseSaved || (input.password && (!account?.proxy.hasPassword || input.proxy.kind === "direct" || input.proxy.password))

  return (
    <>
      <Dialog
        className="account-dialog"
        isOpen={isOpen}
        onOpenChange={(open) => { if (!open && !isBusy) onClose() }}
        purpose="form"
        width={820}
        maxHeight="calc(100dvh - 24px)"
        padding={0}
        aria-label={account ? t("editAccount") : t("addAccount")}
      >
        {isOpen && <form className="account-dialog-form" onSubmit={submit}>
          <Layout
            className="account-dialog-layout"
            height="fill"
            padding={4}
            header={
              <DialogHeader
                title={account ? t("editAccount") : t("addAccount")}
                subtitle={t("accounts")}
                startContent={<span className="account-dialog-icon"><MailPlus aria-hidden="true" /></span>}
                onOpenChange={isBusy ? undefined : (open) => { if (!open) onClose() }}
                hasDivider
              />
            }
            content={
              <LayoutContent className="account-dialog-content" padding={0} isScrollable>
                <div className="account-dialog-sections">
                  {!account && <section className="account-form-section account-preset-section" aria-label={t("preset")}>
                    <div className="account-oauth">
                      <Button label={t("loginGoogle")} variant="secondary" isDisabled={isBusy} onClick={() => void authorize("gmail")} />
                      <Button label={t("loginMicrosoft")} variant="secondary" isDisabled={isBusy} onClick={() => void authorize("exchange")} />
                    </div>
                    {message === "mailOAuthUnavailable" && <p role="alert">{t(message)}</p>}
                    <SegmentedControl label={t("accountProtocol")} value={input.protocol ?? "imap"} onChange={protocol}>
                      <SegmentedControlItem label="IMAP" value="imap" />
                      <SegmentedControlItem label="POP3" value="pop3" />
                      <SegmentedControlItem label="JMAP" value="jmap" />
                    </SegmentedControl>
                    {!jmap && <div className="account-preset-row">
                      {([ ["gmail", "Gmail"], ["outlook", "Outlook"], ["qq", t("providerQqMail")], ["netease", t("provider163Mail")], ["tencent", t("providerTencentExmail")], ["aliyun", t("providerAliyunMail")] ] as const)
                        .map(([id, name]) => <Button key={id} label={name} variant="secondary" size="sm" onClick={() => preset(id, name)} />)}
                      <Button label={t("custom")} icon={<Server aria-hidden="true" />} variant="secondary" size="sm" onClick={() => preset()} />
                    </div>}
                    <small>{t(jmap ? "jmapHelp" : input.protocol === "pop3" ? "popHelp" : "accountDetect")}</small>
                  </section>}
                  {oauth ? <section className="account-form-section">
                    <p>{input.protocol === "exchange" ? "Exchange Online" : "Gmail"} · {input.email}</p>
                    <TextInput label={t("displayName")} value={input.displayName} onChange={(displayName) => setInput({ ...input, displayName })} />
                  </section> : <>
                  <AccountIdentityFields input={input} isEditing={!needsPassword} onChange={identity} />
                  {input.imap.host.trim().toLowerCase() === "imap.gmail.com" && (
                    <section className="account-form-section">
                      <p>{t("gmailAppPasswordHelp")}</p>
                      <a href="https://myaccount.google.com/apppasswords" target="_blank" rel="noopener noreferrer">{t("gmailCreateAppPassword")}</a>
                    </section>
                  )}
                  <AccountServerSettings input={input} onChange={(next) => { manual.current = true; setInput(next) }} />
                  {!jmap && <details className="account-proxy-details" open={input.proxy.kind !== "direct" || undefined}>
                    <summary>{t("proxy")}</summary>
                    <AccountProxySettings input={input} onChange={setInput} />
                  </details>}
                  {account && ((needsPassword && !input.password) || (needsProxy && !input.proxy.password)) && <p className="account-form-section" role="status">{t("mailServerChanged")}</p>}
                  </>}

                  <section className="account-form-section account-default-section">
                    <CheckboxInput label={t("autoSync")} value={Boolean(input.autoSync)} onChange={(autoSync) => setInput({ ...input, autoSync })} />
                    <small>{t("autoSyncHint")}</small>
                    <CheckboxInput label={t("defaultAccount")} value={input.isDefault} onChange={(isDefault) => setInput({ ...input, isDefault })} />
                  </section>

                  {message && message !== "mailOAuthUnavailable" && (
                    <Banner
                      status={message !== "genericError" && message !== "connectionPartial" ? "success" : message === "connectionPartial" ? "warning" : "error"}
                      title={t(message)}
                      description={connectionResult && message === "connectionPartial" ? connectionSummary(connectionResult, t, input.protocol) : undefined}
                      container="section"
                    />
                  )}
                </div>
              </LayoutContent>
            }
            footer={
              <LayoutFooter className="account-dialog-footer" padding={3} hasDivider>
                <span>
                  {account && <Button label={t("delete")} icon={<Trash2 aria-hidden="true" />} variant="destructive" isDisabled={isBusy} onClick={() => void requestDelete()} />}
                </span>
                <span className="account-dialog-actions">
                  <Button label={busy === "test" ? t("testing") : t("testConnection")} variant="secondary" size="lg" isLoading={busy === "test"} isDisabled={isBusy || !isComplete || !canTest} onClick={() => void testConnection()} />
                  <Button label={busy === "save" ? t("saving") : t("save")} variant="primary" size="lg" type="submit" isLoading={busy === "save"} isDisabled={isBusy || !isComplete} />
                </span>
              </LayoutFooter>
            }
          />
        </form>}
      </Dialog>
      {deleteDialog.element}
    </>
  )
}

function normalize(input: AccountInput, editing: boolean): AccountInput {
  const next: AccountInput = structuredClone(input)
  if (editing && !next.password) delete next.password
  if (!next.proxy.password) delete next.proxy.password
  if (!next.proxy.username) delete next.proxy.username
  if (next.proxy.kind === "direct") next.proxy = { kind: "direct" }
  return next
}

function isAccountInputComplete(input: AccountInput, editing: boolean) {
  const requiredText = [input.displayName, input.email, input.username, input.imap.host, input.smtp.host]
  if (requiredText.some((value) => !value.trim())) return false
  if (!editing && !input.password?.trim()) return false
  if (!isValidPort(input.imap.port) || !isValidPort(input.smtp.port)) return false
  if (input.proxy.kind === "direct") return true
  return Boolean(input.proxy.host?.trim() && isValidPort(input.proxy.port))
}

function isValidPort(port: number | null | undefined) {
  return typeof port === "number" && Number.isInteger(port) && port >= 1 && port <= 65_535
}

function connectionSummary(result: ConnectionTestResponse, t: (key: MessageKey, values?: Record<string, string | number>) => string, protocol: AccountInput["protocol"]) {
  const lines = [
    `${protocol === "exchange" ? "Exchange Online" : protocol === "pop3" || protocol === "jmap" ? protocol.toUpperCase() : t("imapServer")}: ${result.imap ? t("connectionPassed") : result.imapError || t("connectionFailed")}`,
    `${t("smtpServer")}: ${result.smtp ? t("connectionPassed") : result.smtpError || t("connectionFailed")}`,
  ]
  if (protocol === "exchange") return lines[0]
  return lines.join("\n")
}
