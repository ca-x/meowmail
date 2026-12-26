import { Button } from "@astryxdesign/core/Button"
import { CheckboxInput } from "@astryxdesign/core/CheckboxInput"
import { Dialog, DialogHeader } from "@astryxdesign/core/Dialog"
import { IconButton } from "@astryxdesign/core/IconButton"
import { TextInput } from "@astryxdesign/core/TextInput"
import { Archive, CheckCheck, Mail, Plus, Search, Trash2 } from "lucide-react"
import { useDeferredValue, useEffect, useMemo, useRef, useState } from "react"

import { api } from "../../app/api"
import type { MessageSummary, PstArchive, Todo } from "../../app/types"
import { useI18n } from "../../i18n/I18nProvider"
import { useImperativeConfirmDialog } from "../../shared/ui/ImperativeConfirmDialog"

export default function LocalTools({ panel, message, onOpenMessage, onClose }: {
  panel: "tasks" | "pst"
  message: MessageSummary | null
  onOpenMessage: (id: string) => void
  onClose: () => void
}) {
  const { t } = useI18n()
  const tasks = panel === "tasks"
  const title = t(tasks ? "todoPanel" : "openPst")
  const toggle = (open: boolean) => { if (!open) onClose() }
  return (
    <Dialog isOpen aria-label={title} onOpenChange={toggle} width={tasks ? 460 : 920} className={`local-tool ${panel}-panel`} maxHeight="calc(100dvh - 24px)" padding={0}>
      <div className="tool-header"><DialogHeader title={title} startContent={tasks ? <CheckCheck aria-hidden /> : <Archive aria-hidden />} onOpenChange={toggle} hasDivider /></div>
      {tasks ? <TaskList message={message} onOpenMessage={onOpenMessage} /> : <PstReader />}
    </Dialog>
  )
}

function TaskList({ message, onOpenMessage }: { message: MessageSummary | null; onOpenMessage: (id: string) => void }) {
  const { t, locale } = useI18n()
  const confirmation = useImperativeConfirmDialog()
  const [tasks, setTasks] = useState<Todo[] | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState(false)
  const [title, setTitle] = useState("")
  const [due, setDue] = useState("")
  const [linked, setLinked] = useState(false)
  const [revision, setRevision] = useState(0)
  useEffect(() => {
    let active = true
    setError(false)
    api.todos().then((next) => { if (active) setTasks(next) }).catch(() => { if (active) setError(true) })
    return () => { active = false }
  }, [revision])

  async function mutate(action: () => Promise<void>) {
    if (busy) return
    setBusy(true)
    try {
      await action()
      setRevision((value) => value + 1)
    } catch {
      setError(true)
    } finally {
      setBusy(false)
    }
  }
  async function remove(task: Todo) {
    if (await confirmation.confirm({ title: t("delete"), description: task.title, actionLabel: t("delete"), actionVariant: "destructive", cancelLabel: t("cancel") })) {
      await mutate(() => api.removeTodo(task.id))
    }
  }
  return <div className="tool-content">
    <form className="task-entry" onSubmit={(event) => {
      event.preventDefault()
      if (title.trim()) void mutate(async () => {
        await api.addTodo(title.trim(), due || undefined, linked ? message?.id : undefined)
        setTitle(""); setDue(""); setLinked(false)
      })
    }}>
      <TextInput label={t("todoTitle")} value={title} onChange={(value) => setTitle(value.slice(0, 300))} width="100%" hasAutoFocus />
      {message && <CheckboxInput label={t("todoFromMail")} value={linked} onChange={(next) => {
        setLinked(next)
        if (next && !title.trim()) setTitle((message.subject || t("noSubject")).slice(0, 300))
      }} />}
      <div className="task-actions">
        <label>{t("todoDue")}<input type="date" value={due} onChange={(event) => setDue(event.target.value)} /></label>
        <Button type="submit" label={t("todoAdd")} variant="primary" icon={<Plus aria-hidden />} isDisabled={busy || !title.trim()} />
      </div>
    </form>
    {error && <p role="alert">{t("genericError")}</p>}
    <p role="status">{!tasks ? (error ? null : t("loading")) : tasks.length ? t("todoLeft", { count: tasks.filter((task) => !task.done).length }) : t("todoEmpty")}</p>
    <ul className="task-list">
      {tasks?.map((task) => <li key={task.id} className={task.done ? "is-done" : undefined}>
        <div>
          <CheckboxInput label={task.title} value={task.done} isDisabled={busy} onChange={(done) => void mutate(() => api.checkTodo(task.id, done))} />
          {task.due && <time dateTime={task.due}>{new Date(`${task.due}T00:00:00`).toLocaleDateString(locale, { dateStyle: "medium" })}</time>}
        </div>
        {task.messageId && <IconButton label={t("todoSource")} variant="ghost" icon={<Mail aria-hidden />} onClick={() => onOpenMessage(task.messageId!)} />}
        <IconButton label={t("delete")} variant="ghost" icon={<Trash2 aria-hidden />} isDisabled={busy} onClick={() => void remove(task)} />
      </li>)}
    </ul>
    {confirmation.element}
  </div>
}

function PstReader() {
  const { t } = useI18n()
  const [archive, setArchive] = useState<PstArchive | null>(null)
  const [query, setQuery] = useState("")
  const [index, setIndex] = useState(0)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState(false)
  const request = useRef<AbortController | null>(null)
  useEffect(() => () => request.current?.abort(), [])
  const search = useDeferredValue(query.toLowerCase().trim())
  const results = useMemo(() => archive?.messages.filter((m) => !search ||
    [m.folder, m.sender, m.subject, m.body].some((v) => v.toLowerCase().includes(search))) ?? [], [archive, search])
  const selected = results[index]
  async function open(file?: File) {
    if (!file) return
    setArchive(null); setQuery(""); setIndex(0)
    if (!/\.pst$/i.test(file.name) || file.size > 128 * 1024 * 1024) return setError(true)
    const controller = new AbortController()
    request.current = controller
    setBusy(true); setError(false)
    try {
      setArchive(await api.openPst(file, controller.signal))
    } catch {
      if (!controller.signal.aborted) setError(true)
    } finally {
      setBusy(false)
    }
  }
  return <div className="tool-content">
    <p id="archive-info">{t("pstInfo")}</p>
    <label className="archive-picker">{t("pstChoose")}
      <input type="file" accept=".pst" aria-describedby="archive-info" disabled={busy} onChange={(event) => void open(event.target.files?.[0])} />
    </label>
    {busy && <p role="status">{t("loading")}</p>}
    {error && <p role="alert">{t("pstInvalid")}</p>}
    {archive && <>
      {archive.truncated && <p role="status">{t("pstPartial")}</p>}
      <div className="archive-search">
        <Search aria-hidden size={18} />
        <TextInput label={t("search")} isLabelHidden placeholder={t("search")} value={query} onChange={(v) => { setQuery(v); setIndex(0) }} width="100%" />
        <span role="status">{t("pstCount", { count: results.length })}</span>
      </div>
      {selected && <div className="archive-view">
        <div className="archive-index">
          {results.map((m, i) => <button key={i} type="button" aria-current={i === index} onClick={() => setIndex(i)}>
            <strong>{m.subject || t("noSubject")}</strong><small>{m.folder} · {m.sender}</small>
          </button>)}
        </div>
        <article key={`${search}-${index}`} tabIndex={0}>
          <h2>{selected.subject || t("noSubject")}</h2><p>{selected.sender}</p>
          <div>{selected.body || t("pstNoBody")}</div>
        </article>
      </div>}
    </>}
  </div>
}
