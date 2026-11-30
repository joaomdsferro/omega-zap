import { useEffect, useState } from "react";
import type { AccountId } from "../accounts/accounts";
import type { Message, MessageInfo, Recipient } from "../backend";
import { initialsFor } from "../lib/avatar";
import { formatDayLabel, formatMessageTime } from "../lib/format";
import type { MessageInfoLayout } from "../settings/settings";
import { Avatar } from "./Avatar";
import { BackIcon, ChevronDownIcon, Ticks } from "./Icons";

interface MessageInfoPanelProps {
  message: Message;
  account?: AccountId;
  load: () => Promise<MessageInfo | null>;
  layout: MessageInfoLayout;
  onClose: () => void;
}

/** "14:02" today, "Yesterday 14:02" or "12 March 2026 14:02" before. */
function stamp(ms: number) {
  const iso = new Date(ms).toISOString();
  const day = formatDayLabel(iso);
  return day === "Today" ? formatMessageTime(iso) : `${day} ${formatMessageTime(iso)}`;
}

/** Who got and read a message of ours, and when, beside the chat. */
export function MessageInfoPanel({ message, account, load, layout, onClose }: MessageInfoPanelProps) {
  const [info, setInfo] = useState<MessageInfo | null | undefined>(undefined);

  // Asked again when the ticks move, so a receipt that just came shows.
  useEffect(() => {
    let alive = true;
    load()
      .then((loaded) => alive && setInfo(loaded))
      .catch(() => alive && setInfo(null));
    return () => {
      alive = false;
    };
  }, [load, message.status]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.preventDefault();
      onClose();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  const recipients = info?.recipients ?? [];
  // Messages sent before receipts were kept have ticks but no names.
  const unknown = info && info.status && info.status !== "sent" && !recipients.some((r) => r.deliveredAt);

  return (
    <aside
      className="absolute inset-y-0 right-0 z-40 flex w-[min(420px,100%)] flex-col border-l border-(--divider) bg-(--panel-bg)"
      aria-label="Message info"
    >
      <header className="flex h-15 shrink-0 items-center gap-4 bg-(--panel-header-bg) px-3">
        <button
          type="button"
          onClick={onClose}
          aria-label="Back"
          className="flex h-10 w-10 items-center justify-center rounded-full text-(--icon) hover:bg-(--hover-bg)"
        >
          <BackIcon size={22} />
        </button>
        <h2 className="text-[16px] text-(--text-primary)">Message info</h2>
      </header>
      <div className="flex-1 overflow-y-auto">
        <Preview message={message} account={account} />
        {info === undefined ? (
          <p className="px-6 py-6 text-[14px] text-(--text-secondary)">Loading…</p>
        ) : info === null ? (
          <p className="px-6 py-6 text-[14px] text-(--text-secondary)">There is no info for this message.</p>
        ) : unknown || recipients.length === 0 ? (
          <div className="px-6 py-5 text-[14px] text-(--text-secondary)">
            <p className="text-(--text-primary)">Sent {stamp(info.sentAt)}</p>
            <p className="mt-2">
              {unknown
                ? "Who got and read it isn't known: that is only kept for messages sent since this update."
                : "Nobody has got it yet."}
            </p>
          </div>
        ) : layout === "whatsapp" ? (
          <WhatsAppLayout recipients={recipients} />
        ) : layout === "signal" ? (
          <SignalLayout info={info} recipients={recipients} />
        ) : (
          <ProgressLayout info={info} recipients={recipients} />
        )}
      </div>
    </aside>
  );
}

function Preview({ message, account }: { message: Message; account?: AccountId }) {
  const text = message.text || message.mediaLabel || message.imageLabel || "Message";
  return (
    <div className="flex justify-end bg-(--chat-bg) px-4 py-5">
      <div className="max-w-[85%] rounded-lg bg-(--bubble-out) px-2.5 pt-1.5 pb-1 text-[14.2px] text-(--text-primary)">
        <span className="line-clamp-6 whitespace-pre-wrap break-words">{text}</span>
        <span className="float-right mt-1.5 -mb-1 ml-2.5 flex items-center gap-1 text-[11px] text-(--text-secondary)">
          {formatMessageTime(message.sentAt)}
          <Ticks status={message.status} account={account} />
        </span>
      </div>
    </div>
  );
}

function Person({ person, children, size = 40 }: { person: Recipient; children?: React.ReactNode; size?: number }) {
  return (
    <li className="flex items-center gap-3.5 px-6 py-2.5">
      <Avatar name={person.name} initials={initialsFor(person.name)} hue={person.avatarHue} src={person.avatarUrl} size={size} />
      {children}
    </li>
  );
}

/** Omega Zap's own: how far it got at a glance, then everyone with where they are. */
function ProgressLayout({ info, recipients }: { info: MessageInfo; recipients: Recipient[] }) {
  const read = recipients.filter((r) => r.readAt).length;
  const delivered = recipients.filter((r) => r.deliveredAt).length;
  const total = recipients.length;
  const waiting = total - delivered;
  return (
    <>
      {info.isGroup ? (
        <div className="border-b border-(--divider) px-6 pt-4 pb-3">
          <p className="text-[14px] text-(--text-secondary)">
            <span className="text-[22px] font-semibold text-(--text-primary)">
              {read} of {total}
            </span>{" "}
            {read === 1 ? "has" : "have"} read it
          </p>
          <div
            className="mt-2 mb-1.5 flex h-1.5 overflow-hidden rounded-full bg-(--hover-bg)"
            role="img"
            aria-label={`${read} read, ${delivered - read} delivered, ${waiting} waiting`}
          >
            <span className="h-full bg-(--tick-read)" style={{ width: `${(read / total) * 100}%` }} />
            <span className="h-full bg-(--text-secondary) opacity-50" style={{ width: `${((delivered - read) / total) * 100}%` }} />
          </div>
          <p className="text-[13px] text-(--text-secondary)">
            {delivered} delivered · {waiting} waiting
          </p>
        </div>
      ) : null}
      <ul className="py-1">
        {recipients.map((person) => (
          <Person key={person.id} person={person}>
            <span className="min-w-0 flex-1">
              <span className="block truncate text-[16px] text-(--text-primary)">{person.name}</span>
              {person.readAt && person.deliveredAt ? (
                <span className="block text-[13px] text-(--text-secondary)">Delivered {stamp(person.deliveredAt)}</span>
              ) : !person.deliveredAt ? (
                <span className="block text-[13px] text-(--text-secondary)">Not delivered yet</span>
              ) : null}
            </span>
            {person.readAt ? (
              <span className="flex shrink-0 items-center gap-1 rounded-full bg-[color-mix(in_oklab,var(--tick-read)_16%,transparent)] px-2 py-0.5 text-[12px] text-(--text-primary)">
                <Ticks status="read" size={14} /> Read {stamp(person.readAt)}
              </span>
            ) : person.deliveredAt ? (
              <span className="shrink-0 rounded-full bg-(--hover-bg) px-2 py-0.5 text-[12px] text-(--text-secondary)">
                Delivered {stamp(person.deliveredAt)}
              </span>
            ) : (
              <span className="shrink-0 rounded-full border border-dashed border-(--divider) px-2 py-0.5 text-[12px] text-(--text-secondary)">
                Waiting
              </span>
            )}
          </Person>
        ))}
      </ul>
    </>
  );
}

/** As WhatsApp lists it: read by, delivered to, and the rest folded away. */
function WhatsAppLayout({ recipients }: { recipients: Recipient[] }) {
  const [showRest, setShowRest] = useState(false);
  const read = recipients.filter((r) => r.readAt);
  const delivered = recipients.filter((r) => r.deliveredAt && !r.readAt);
  const rest = recipients.filter((r) => !r.deliveredAt);
  const heading = "flex items-center gap-2 px-6 pt-4 pb-1.5 text-[14px]";
  const row = (person: Recipient, at?: number) => (
    <Person key={person.id} person={person}>
      <span className="min-w-0 flex-1 truncate text-[16px] text-(--text-primary)">{person.name}</span>
      {at ? <span className="shrink-0 text-[13px] text-(--text-secondary)">{stamp(at)}</span> : null}
    </Person>
  );
  return (
    <>
      {read.length ? (
        <section className="border-b border-(--divider) pb-1">
          <h3 className={`${heading} text-(--text-secondary)`}>
            <Ticks status="read" size={16} /> Read by
          </h3>
          <ul>{read.map((p) => row(p, p.readAt))}</ul>
        </section>
      ) : null}
      {delivered.length ? (
        <section className="border-b border-(--divider) pb-1">
          <h3 className={`${heading} text-(--text-secondary)`}>
            <Ticks status="delivered" size={16} /> Delivered to
          </h3>
          <ul>{delivered.map((p) => row(p, p.deliveredAt))}</ul>
        </section>
      ) : null}
      {rest.length ? (
        <section>
          <button
            type="button"
            onClick={() => setShowRest((shown) => !shown)}
            aria-expanded={showRest}
            className="flex w-full items-center justify-between px-6 py-3 text-[14px] text-(--text-secondary) hover:bg-(--hover-bg)"
          >
            {rest.length} remaining
            <ChevronDownIcon size={20} className={showRest ? "rotate-180" : undefined} />
          </button>
          {showRest ? <ul>{rest.map((p) => row(p))}</ul> : null}
        </section>
      ) : null}
    </>
  );
}

/** As Signal lists it: when it went, then compact groups with counts. */
function SignalLayout({ info, recipients }: { info: MessageInfo; recipients: Recipient[] }) {
  const groups: [string, Recipient[], (r: Recipient) => number | undefined][] = [
    ["Read", recipients.filter((r) => r.readAt), (r) => r.readAt],
    ["Delivered", recipients.filter((r) => r.deliveredAt && !r.readAt), (r) => r.deliveredAt],
    ["Sent", recipients.filter((r) => !r.deliveredAt), () => undefined],
  ];
  return (
    <>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 border-b border-(--divider) px-6 py-3 text-[14px]">
        <dt className="text-(--text-secondary)">Sent</dt>
        <dd className="text-right text-(--text-primary)">{stamp(info.sentAt)}</dd>
      </dl>
      {groups.map(([title, people, at]) =>
        people.length ? (
          <section key={title}>
            <h3 className="flex px-6 pt-4 pb-1 text-[14px] text-(--text-secondary)">
              {title}
              <span className="ml-auto text-[13px]">{people.length}</span>
            </h3>
            <ul>
              {people.map((person) => {
                const when = at(person);
                return (
                  <Person key={person.id} person={person} size={32}>
                    <span className="min-w-0 flex-1 truncate text-[15px] text-(--text-primary)">{person.name}</span>
                    {when ? <span className="shrink-0 text-[13px] text-(--text-secondary)">{stamp(when)}</span> : null}
                  </Person>
                );
              })}
            </ul>
          </section>
        ) : null,
      )}
    </>
  );
}
