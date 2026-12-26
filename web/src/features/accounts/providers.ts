import type { AccountInput } from "../../app/types"

interface Preset {
  label: string
  domains: string[]
  host: string
  incoming?: string
  starttls?: boolean
  imapOnly?: boolean
}

// Match complete domains only. Never derive a mail host from untrusted input.
const providers = {
  gmail: { label: "Gmail", domains: ["gmail.com", "googlemail.com"], host: "gmail.com" },
  outlook: {
    label: "Outlook", domains: ["outlook.com", "hotmail.com", "live.com", "msn.com"],
    host: "office365.com", incoming: "outlook.office365.com", starttls: true,
  },
  qq: { label: "QQ", domains: ["qq.com", "foxmail.com"], host: "qq.com" },
  netease: { label: "163", domains: ["163.com"], host: "163.com" },
  mail126: { label: "126", domains: ["126.com"], host: "126.com" },
  yeah: { label: "Yeah", domains: ["yeah.net"], host: "yeah.net" },
  icloud: { label: "iCloud", domains: ["icloud.com", "me.com", "mac.com"], host: "mail.me.com", starttls: true, imapOnly: true },
  yahoo: { label: "Yahoo", domains: ["yahoo.com", "ymail.com"], host: "mail.yahoo.com" },
  fastmail: { label: "Fastmail", domains: ["fastmail.com", "fastmail.fm"], host: "fastmail.com" },
  zoho: { label: "Zoho", domains: ["zoho.com"], host: "zoho.com" },
  tencent: { label: "Tencent Exmail", domains: [], host: "exmail.qq.com" },
  aliyun: { label: "Alibaba Mail", domains: [], host: "qiye.aliyun.com" },
} satisfies Record<string, Preset>

export type Provider = keyof typeof providers
const byDomain = new Map((Object.keys(providers) as Provider[]).flatMap((id) =>
  providers[id].domains.map((domain) => [domain, id] as const),
))

export function detect(email: string) {
  const parts = email.trim().toLowerCase().split("@")
  return parts.length === 2 && parts[0] ? byDomain.get(parts[1]) : undefined
}

export function configure(input: AccountInput, id?: Provider, name?: string): AccountInput {
  const preset: Preset | undefined = id && providers[id]
  const pop = input.protocol === "pop3"
  const host = !preset || (pop && preset.imapOnly) ? "" : preset.incoming ?? `${pop ? "pop" : "imap"}.${preset.host}`
  return {
    ...input,
    displayName: input.displayName || name || preset?.label || "",
    imap: { host, port: pop ? 995 : 993, security: "tls" },
    smtp: {
      host: preset ? `smtp.${preset.host}` : "",
      port: preset?.starttls ? 587 : 465,
      security: preset?.starttls ? "starttls" : "tls",
    },
  }
}
