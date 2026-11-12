import { useLayoutEffect, useRef, useState } from "react";
import type { ComponentType, RefObject } from "react";
import { BoldIcon, BulletsIcon, CodeIcon, ItalicIcon, MonospaceIcon, NumbersIcon, QuoteIcon, StrikeIcon } from "./Icons";
import type { LineBlock, MessageInputHandle } from "./MessageInput";

/**
 * Ways into WhatsApp's formatting for people who don't know its characters:
 * a row of named styles that the Aa button opens, each saying what to type
 * for it, and a small bar over text as it is selected.
 */

interface Format {
  id: string;
  /** Its name on the chip. */
  short: string;
  name: string;
  Icon: ComponentType<{ size?: number }>;
  /** What to type for it, said in the line under the chips. */
  how: string;
  shortcut?: string;
  apply: (input: MessageInputHandle) => void;
}

const wrap = (mark: string) => (input: MessageInputHandle) => input.wrap(mark);
const block = (kind: LineBlock) => (input: MessageInputHandle) => input.block(kind);

export const FORMATS: Format[] = [
  { id: "bold", short: "Bold", name: "Bold", Icon: BoldIcon, how: "*text*", shortcut: "Ctrl+B", apply: wrap("*") },
  { id: "italic", short: "Italic", name: "Italic", Icon: ItalicIcon, how: "_text_", shortcut: "Ctrl+I", apply: wrap("_") },
  { id: "strike", short: "Strike", name: "Strikethrough", Icon: StrikeIcon, how: "~text~", shortcut: "Ctrl+Shift+X", apply: wrap("~") },
  { id: "code", short: "Code", name: "Inline code", Icon: CodeIcon, how: "`text`", apply: wrap("`") },
  { id: "mono", short: "Monospace", name: "Monospace", Icon: MonospaceIcon, how: "```text```", shortcut: "Ctrl+Shift+M", apply: wrap("```") },
  { id: "quote", short: "Quote", name: "Quote", Icon: QuoteIcon, how: "> at the start of a line", apply: block("quote") },
  { id: "bullet", short: "Bullets", name: "Bulleted list", Icon: BulletsIcon, how: "- at the start of a line", apply: block("bullet") },
  { id: "number", short: "Numbers", name: "Numbered list", Icon: NumbersIcon, how: "1. at the start of a line", apply: block("number") },
];

function Characters({ format }: { format: Format }) {
  const [code, rest] = format.how.includes(" at ") ? format.how.split(/ (?=at )/) : [format.how, ""];
  return (
    <>
      <span className="font-medium text-(--text-primary)">{format.name}:</span>{" "}
      <code className="rounded-sm bg-(--quote-bg) px-1 py-px font-mono text-[12px] text-(--text-primary)">{code}</code>
      {rest ? ` ${rest}` : ""}
      {format.shortcut ? <span> · {format.shortcut}</span> : null}
    </>
  );
}

/** The named styles over the text box, with what to type for the one pointed at. */
export function FormatChips({ input }: { input: RefObject<MessageInputHandle | null> }) {
  const [shown, setShown] = useState<Format | null>(null);
  return (
    <div className="px-4 pt-2">
      <div role="toolbar" aria-label="Formatting" className="flex flex-wrap gap-1.5">
        {FORMATS.map((format) => (
          <button
            key={format.id}
            type="button"
            // Pressing down here would take the cursor and the selection out of the box.
            onPointerDown={(event) => event.preventDefault()}
            onClick={() => input.current && format.apply(input.current)}
            onPointerEnter={() => setShown(format)}
            onPointerLeave={() => setShown(null)}
            onFocus={() => setShown(format)}
            onBlur={() => setShown(null)}
            aria-label={`${format.name}, ${format.how}`}
            className="inline-flex h-7.5 items-center gap-1.5 rounded-full border border-(--divider) bg-(--composer-input-bg) px-2.5 text-[13px] text-(--text-primary) hover:border-(--accent) focus-visible:border-(--accent) focus-visible:outline-none"
          >
            <span className="text-(--icon)">
              <format.Icon size={16} />
            </span>
            {format.short}
          </button>
        ))}
      </div>
      <p className="min-h-6 truncate pt-1.5 text-[12.5px] text-(--text-secondary)" aria-live="polite">
        {shown ? <Characters format={shown} /> : "Select text and pick a style, or type the characters shown here."}
      </p>
    </div>
  );
}

const BAR_STYLES = ["bold", "italic", "strike", "code", "mono"];

/** A small bar over selected text. `rect` is the selection, `within` the box it is placed in. */
export function SelectionBar({
  input,
  rect,
  within,
  onMore,
}: {
  input: RefObject<MessageInputHandle | null>;
  rect: DOMRect;
  within: RefObject<HTMLElement | null>;
  onMore: () => void;
}) {
  const bar = useRef<HTMLDivElement>(null);
  const [left, setLeft] = useState<number | null>(null);
  const box = within.current?.getBoundingClientRect();
  const top = box ? rect.top - box.top - 8 : 0;

  // Centred over the selection, but kept inside the composer.
  useLayoutEffect(() => {
    const width = bar.current?.offsetWidth ?? 0;
    const area = within.current?.getBoundingClientRect();
    if (!area) return;
    const centre = rect.left + rect.width / 2 - area.left;
    setLeft(Math.min(Math.max(8, centre - width / 2), area.width - width - 8));
  }, [rect, within]);

  const button =
    "flex h-8 w-8 items-center justify-center rounded-md text-(--panel-bg) hover:bg-[color-mix(in_srgb,var(--panel-bg)_18%,transparent)]";
  const quote = FORMATS.find((f) => f.id === "quote")!;
  return (
    <div
      ref={bar}
      role="toolbar"
      aria-label="Format the selected text"
      onPointerDown={(event) => event.preventDefault()}
      className="absolute z-40 flex items-center gap-0.5 rounded-[10px] bg-(--text-primary) p-1"
      style={{
        left: left ?? 0,
        top,
        transform: "translateY(-100%)",
        visibility: left === null ? "hidden" : "visible",
        boxShadow: "0 6px 20px rgba(0,0,0,.3)",
      }}
    >
      {FORMATS.filter((f) => BAR_STYLES.includes(f.id)).map((format) => (
        <button
          key={format.id}
          type="button"
          onClick={() => input.current && format.apply(input.current)}
          aria-label={format.name}
          title={format.shortcut ? `${format.name} (${format.shortcut})` : format.name}
          className={button}
        >
          <format.Icon size={18} />
        </button>
      ))}
      <span className="mx-1 h-5 w-px bg-[color-mix(in_srgb,var(--panel-bg)_30%,transparent)]" aria-hidden />
      <button type="button" onClick={() => input.current && quote.apply(input.current)} aria-label="Quote" title="Quote" className={button}>
        <QuoteIcon size={18} />
      </button>
      <button
        type="button"
        onClick={onMore}
        className="h-8 rounded-md px-2 text-[12.5px] text-[color-mix(in_srgb,var(--panel-bg)_75%,transparent)] hover:bg-[color-mix(in_srgb,var(--panel-bg)_18%,transparent)]"
      >
        More
      </button>
    </div>
  );
}
