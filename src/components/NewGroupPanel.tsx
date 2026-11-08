import { useMemo, useRef, useState, type ReactNode } from "react";
import type { Contact } from "../backend";
import { fold } from "../lib/search";
import { useVirtualRows } from "../lib/useVirtualRows";
import { Avatar } from "./Avatar";
import { BackIcon, CheckIcon, ChevronRightIcon, CloseIcon, GroupIcon } from "./Icons";

interface NewGroupPanelProps {
  /** The contacts of the account the group is made on; `null` while they load. */
  contacts: Contact[] | null;
  onBack: () => void;
  /** Makes the group; a rejection is shown on the name step. */
  onCreate: (name: string, members: Contact[]) => Promise<void>;
}

/** Height of a contact row (`h-18`), in px. */
const ROW_PX = 72;
/** WhatsApp's limit on a group's name. */
const NAME_MAX = 100;

const byName = new Intl.Collator(undefined, { sensitivity: "base" });

/** WhatsApp's "New group": pick the members, then name it. */
export function NewGroupPanel({ contacts, onBack, onCreate }: NewGroupPanelProps) {
  const [step, setStep] = useState<"members" | "name">("members");
  const [query, setQuery] = useState("");
  const [picked, setPicked] = useState<Contact[]>([]);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const search = useRef<HTMLInputElement>(null);

  const found = useMemo(() => {
    const people = (contacts ?? []).filter((c) => !c.isMe).sort((a, b) => byName.compare(a.name, b.name));
    const q = fold(query.trim());
    if (!q) return people;
    const digits = q.replace(/\D/g, "");
    return people.filter((c) => fold(c.name).includes(q) || (digits.length >= 3 && c.phone?.replace(/\D/g, "").includes(digits)));
  }, [contacts, query]);

  const listRef = useRef<HTMLUListElement>(null);
  const tops = useMemo(() => found.map((_, i) => i * ROW_PX).concat(found.length * ROW_PX), [found]);
  const { start, end } = useVirtualRows(listRef, tops);

  function toggle(contact: Contact) {
    setPicked((prev) => (prev.some((p) => p.id === contact.id) ? prev.filter((p) => p.id !== contact.id) : [...prev, contact]));
    // Picking from a search starts the next search afresh, as WhatsApp does.
    if (query) setQuery("");
    search.current?.focus();
  }

  async function create() {
    const subject = name.trim();
    if (!subject || busy) return;
    setBusy(true);
    setProblem(null);
    try {
      await onCreate(subject, picked);
    } catch (e) {
      setProblem(String(e instanceof Error ? e.message : e));
      setBusy(false);
    }
  }

  const header = (title: string, back: () => void, label: string) => (
    <header className="flex h-15 shrink-0 items-center gap-4 px-4">
      <button
        type="button"
        onClick={back}
        disabled={busy}
        aria-label={label}
        className="flex h-9 w-9 items-center justify-center rounded-full text-(--icon) hover:bg-(--hover-bg)"
      >
        <BackIcon size={22} />
      </button>
      <h1 className="text-[17px] font-medium text-(--text-primary)">{title}</h1>
    </header>
  );

  const roundButton = (label: string, onClick: () => void, disabled: boolean, icon: ReactNode) => (
    <div className="flex shrink-0 justify-center py-6">
      <button
        type="button"
        onClick={onClick}
        disabled={disabled}
        aria-label={label}
        title={label}
        className="flex size-13 items-center justify-center rounded-full bg-(--accent) text-(--on-accent) shadow-md hover:brightness-95 disabled:opacity-60"
      >
        {icon}
      </button>
    </div>
  );

  if (step === "name") {
    return (
      <div className="flex h-full flex-col bg-(--panel-bg)">
        {header("New group", () => setStep("members"), "Back to members")}
        <div className="flex flex-col items-center gap-6 px-6 pt-6">
          <span className="flex size-30 items-center justify-center rounded-full bg-(--hover-bg) text-(--text-secondary)" aria-hidden>
            <GroupIcon size={56} />
          </span>
          <label className="w-full">
            <span className="sr-only">Group name</span>
            <input
              autoFocus
              value={name}
              maxLength={NAME_MAX}
              onChange={(e) => {
                setName(e.target.value);
                setProblem(null);
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter") void create();
                else if (e.key === "Escape" && !busy) {
                  e.preventDefault();
                  setStep("members");
                }
              }}
              placeholder="Group name"
              className="h-10 w-full border-b-2 border-(--divider) bg-transparent text-[16px] text-(--text-primary) outline-none placeholder:text-(--text-secondary) focus:border-(--accent) focus-visible:outline-none"
            />
            <span className="mt-1 block text-right text-[12px] text-(--text-secondary)" aria-hidden>
              {NAME_MAX - name.length}
            </span>
          </label>
          <p className="w-full text-[14px] text-(--text-secondary)">
            {picked.length === 1 ? "You and 1 member" : `You and ${picked.length} members`}: {picked.map((p) => p.name).join(", ")}
          </p>
          {problem ? (
            <p role="alert" className="w-full text-[13.5px] text-(--danger)">
              {problem}
            </p>
          ) : null}
        </div>
        <div className="flex-1" />
        {roundButton(busy ? "Creating group…" : "Create group", () => void create(), busy || !name.trim(), <CheckIcon size={26} />)}
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col bg-(--panel-bg)">
      {header("Add group members", onBack, "Back to new chat")}

      <div className="border-b border-(--divider) px-3 pb-2">
        {picked.length ? (
          <ul className="mb-2 flex max-h-32 flex-wrap gap-1.5 overflow-y-auto" aria-label="Members picked">
            {picked.map((p) => (
              <li key={p.id}>
                <button
                  type="button"
                  onClick={() => toggle(p)}
                  aria-label={`Remove ${p.name}`}
                  className="flex items-center gap-1.5 rounded-full bg-(--hover-bg) py-0.5 pr-2 pl-0.5"
                >
                  <Avatar name={p.name} initials={p.initials} hue={p.avatarHue} src={p.avatarUrl} size={24} />
                  <span className="max-w-32 truncate text-[13.5px] text-(--text-primary)">{p.name}</span>
                  <CloseIcon size={12} className="text-(--text-secondary)" />
                </button>
              </li>
            ))}
          </ul>
        ) : null}
        <input
          ref={search}
          autoFocus
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.preventDefault();
              if (query) setQuery("");
              else onBack();
            } else if (e.key === "Backspace" && !query && picked.length) {
              setPicked((prev) => prev.slice(0, -1));
            } else if (e.key === "Enter" && picked.length) {
              setStep("name");
            }
          }}
          placeholder="Search name or number"
          aria-label="Search contacts"
          className="h-10 w-full rounded-full border-2 border-transparent bg-(--search-bg) px-4 text-[15px] text-(--text-primary) outline-none placeholder:text-(--text-secondary) focus:border-(--accent) focus-visible:outline-none"
        />
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto">
        {contacts === null ? <p className="px-6 py-10 text-center text-[14px] text-(--text-secondary)">Loading contacts…</p> : null}
        {contacts && found.length === 0 ? (
          <p className="px-6 py-10 text-center text-[14px] text-(--text-secondary)">
            {query ? "No contacts match." : "Your contacts will appear here once they sync."}
          </p>
        ) : null}
        <ul ref={listRef} aria-label="Contacts" style={{ paddingTop: tops[start], paddingBottom: tops[found.length] - tops[end] }}>
          {found.slice(start, end).map((contact) => {
            const on = picked.some((p) => p.id === contact.id);
            return (
              <li key={contact.id}>
                <button
                  type="button"
                  role="checkbox"
                  aria-checked={on}
                  onClick={() => toggle(contact)}
                  className="flex h-18 w-full items-center gap-4 px-4 text-left hover:bg-(--hover-bg)"
                >
                  <Avatar name={contact.name} initials={contact.initials} hue={contact.avatarHue} src={contact.avatarUrl} size={49} />
                  <span className="flex min-w-0 flex-1 flex-col border-b border-(--divider) py-3.5">
                    <span className="truncate text-[17px] leading-5.25 text-(--text-primary)">{contact.name}</span>
                    {contact.phone && contact.phone !== contact.name ? (
                      <span className="truncate text-[14px] leading-5 text-(--text-secondary)">{contact.phone}</span>
                    ) : null}
                  </span>
                  <span
                    aria-hidden
                    className={[
                      "flex size-5 shrink-0 items-center justify-center rounded border-2",
                      on ? "border-(--accent) bg-(--accent) text-(--on-accent)" : "border-(--text-secondary)/60",
                    ].join(" ")}
                  >
                    {on ? <CheckIcon size={14} /> : null}
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      </div>

      {picked.length ? roundButton("Next", () => setStep("name"), false, <ChevronRightIcon size={28} />) : null}
    </div>
  );
}
