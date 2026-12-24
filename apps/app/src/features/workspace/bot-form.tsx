import { Select } from "@vibeface/uiarc/select/select.tsx"
"use client"

import { FieldNote,FormField } from "@/components/arc/form-field"
import { BusyIcon,InlineError } from "@/components/arc/product-kit"
import { Link,useNavigate } from "@tanstack/react-router"
import { useDevice } from "@vibeface/client/identity/context.tsx"
import { deviceCopy, setUpOnManager } from "@vibeface/client/identity/copy.ts"
import { messageOf } from "@vibeface/client/lib/node.ts"
import { botCopy,folderLabels,folderSetup,pendingBotCopy,projectChoices,projectKey } from "@vibeface/client/workspace/bot-settings.ts"
import { useWorkspace } from "@vibeface/client/workspace/context.tsx"
import { cooperationExamples } from '@vibeface/client/chat/first-cooperation.ts'
import { nodeName } from "@vibeface/client/workspace/labels.ts"
import { Button } from "@vibeface/uiarc/button/button.tsx"
import { Drawer,DrawerContent } from "@vibeface/uiarc/drawer/drawer.tsx"
import { Input } from "@vibeface/uiarc/input/input.tsx"
import { Textarea } from "@vibeface/uiarc/textarea/textarea.tsx"
import { ChevronRight,Plus } from "lucide-react"
import { useEffect,useRef,useState,type FormEvent } from "react"

type BotFormProps = {
  open: boolean
  onOpenChange(open: boolean): void
  restoreFocus(): void
}


export function BotForm({ open, onOpenChange, restoreFocus }: BotFormProps) {
  const workspace = useWorkspace()
  const navigate = useNavigate()
  const { directory, ready } = useDevice()
  const pending = workspace.pendingBot
  const rejected = pending?.submission?.state === "rejected"
  const [name, setName] = useState("")
  const [instructions, setInstructions] = useState("")
  const [selectedProject, setSelectedProject] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [nameError, setNameError] = useState("")
  const nameInput = useRef<HTMLInputElement>(null)
  const submitting = useRef(false)
  const pendingId = useRef<string | null>(null)
  useEffect(() => { submitting.current = false; setBusy(false); setError(""); setNameError("") }, [workspace.generation])
  const setup = ready ? folderSetup(workspace.nodes, ready.principal, ready.entry.device_id) : undefined
  const botDevice = setup?.add ?? false
  const setupDevice = pending ? undefined : setup?.device
  const projects = projectChoices(workspace.nodes, (node, index) => nodeName(node.device_id, { nodes: workspace.nodes, directory }, node.local ? "这台电脑" : deviceCopy.unnamed(index)))
  const savedProject = pending?.project
  const savedProjectLabel = savedProject
    ? projects.find((item) => item.key === projectKey(savedProject))?.label ?? `${nodeName(savedProject.target_node, { nodes: workspace.nodes, directory }, deviceCopy.originalDevice)} · ${savedProject.cwd}`
    : folderLabels.none

  useEffect(() => {
    const previous = pendingId.current
    pendingId.current = pending?.bot_id ?? null
    // Refresh can confirm creation while this drawer is closed. A rejected request keeps its editable fields.
    if (!pending && previous && workspace.bots.some((bot) => bot.bot_id === previous)) clearDraft()
  }, [pending?.bot_id, workspace.bots])

  useEffect(() => {
    if (!open) return
    // The shell retains unsent fields across close/settings; its network/principal key isolates drafts.
    if (pending) {
      setName(pending.name)
      setInstructions(pending.instructions)
      setSelectedProject(pending.project ? projectKey(pending.project) : "")
    }
    setError("")
    setNameError("")
  }, [open, pending?.bot_id, workspace.generation])

  function clearDraft() {
    setName("")
    setInstructions("")
    setSelectedProject("")
    setError("")
    setNameError("")
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (submitting.current) return
    if (!pending && !name.trim()) { setNameError("还没填名称"); nameInput.current?.focus(); return }
    const selected = selectedProject ? projects.find((item) => item.key === selectedProject) : undefined
    if (!pending && selectedProject && !selected) {
      setError("这个文件夹现在用不了，换一个或不选。")
      return
    }
    submitting.current = true; setBusy(true); setError(""); setNameError("")
    try {
      const bot = await workspace.createBot(pending ? {
        name: pending.name, instructions: pending.instructions, project: pending.project,
      } : {
        name: name.trim(), instructions, project: selected?.project,
      })
      if (workspace.isCurrent()) { if (bot) clearDraft(); onOpenChange(false); if (bot) void navigate({ to: "/b/$botId", params: { botId: bot.bot_id } }) }
    } catch (cause) { if (workspace.isCurrent()) setError(messageOf(cause)) }
    finally { if (workspace.isCurrent()) { submitting.current = false; setBusy(false) } }
  }

  return (
    <Drawer open={open} onOpenChange={onOpenChange}>
      <DrawerContent title={pending ? pendingBotCopy.retry : "新 Bot"} description={pending ? pendingBotCopy.unconfirmed : "给它起个名字，创建后再交代想完成的事。"} className="!w-full max-sm:!border-l-0 overflow-y-auto sm:!max-w-lg" onCloseAutoFocus={(event) => { event.preventDefault(); restoreFocus() }}>
        <form className="space-y-6 pb-[env(safe-area-inset-bottom)]" noValidate onSubmit={(event) => { void submit(event) }}>
          {pending && rejected && !busy ? <p role="status" className="rounded-control bg-surface-muted p-3 text-sm">{pendingBotCopy.rejected}</p> : null}
          <FormField>
            <Input label="名称" id="bot-name" name="bot-name" ref={nameInput} error={nameError} autoComplete="off" required maxLength={512} value={name} readOnly={Boolean(pending)} disabled={busy} onChange={(event) => { setName(event.target.value); setNameError("") }} placeholder={pendingBotCopy.namePlaceholder} />
          </FormField>
          <FormField>
            <Textarea label={pendingBotCopy.responsibilityLabel} description="可选" id="bot-instructions" name="bot-instructions" maxLength={8192} value={instructions} readOnly={Boolean(pending)} disabled={busy} onChange={(event) => setInstructions(event.target.value)} placeholder={pendingBotCopy.instructionsPlaceholder} />
            <div className="mt-2 flex flex-wrap gap-2">{cooperationExamples.map(example => <Button key={example.label} type="button" variant="secondary" size="sm" disabled={Boolean(pending) || busy} onClick={() => setInstructions(current => `${current.trim()}${current.trim() ? '\n\n' : ''}${example.text}`)}>{example.label}</Button>)}</div>
            <FieldNote>{pendingBotCopy.instructionsNote}</FieldNote>
          </FormField>
          <FormField>
            {pending ? <Input label={folderLabels.project} description="可选" id="bot-project" readOnly value={savedProjectLabel} aria-describedby={pending.project ? undefined : "bot-project-help"} /> : (
              <Select label={folderLabels.project} description="可选" id="bot-project" name="bot-project" className="w-full" disabled={busy} value={"arc:" + selectedProject} onValueChange={selected => { const value = selected.slice(4);  setSelectedProject(value)  }} options={[{ value: "arc:", label: folderLabels.none }, ...(selectedProject && !projects.some((item) => item.key === selectedProject) ? [{ value: "arc:" + selectedProject, label: "原来的文件夹用不了", disabled: true }] : []), ...projects.map((item) => ({ value: "arc:" + item.key, label: item.label }))]} />
            )}
            {projects.length || pending?.project ? null : <FieldNote id="bot-project-help" className="flex flex-wrap items-center gap-x-2">
              {botDevice ? pendingBotCopy.noFolders : pendingBotCopy.foldersAfterDevice}
              {setupDevice ? <span><Link to="/devices/$deviceId" params={{ deviceId: setupDevice }} className="hit-area relative inline-flex items-center gap-0.5 font-medium text-foreground underline-offset-4 hover:underline max-md:min-h-11" onClick={() => onOpenChange(false)}>
                {botDevice ? botCopy.goAdd : botCopy.goSetup}<ChevronRight aria-hidden="true" className="size-3.5" />
              </Link></span> : pending || !ready ? null : <span>{setUpOnManager((directory?.members ?? []).filter((member) => member.manage).map((member) => member.name))}</span>}
            </FieldNote>}
          </FormField>
          <InlineError error={error} />
          <div className="flex flex-wrap justify-end gap-2">
            <Button type="button" variant="ghost" onClick={() => { if (!pending) clearDraft(); onOpenChange(false) }}>取消</Button>
            <Button type="submit" disabled={busy || !workspace.writable} aria-busy={busy || undefined}>
              <BusyIcon busy={busy} icon={Plus} />{pending ? pendingBotCopy.retry : "创建"}
            </Button>
          </div>
          {!workspace.writable ? <p role="status" className="text-sm text-secondary">{workspace.writeNotice || pendingBotCopy.createWhenOnline}</p> : null}
        </form>
      </DrawerContent>
    </Drawer>
  )
}
