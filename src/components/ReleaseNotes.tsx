import { Fragment, type ReactNode } from "react";
import { ExternalLink } from "lucide-react";

type Props = { text: string; onLink: (url: string) => void };

type Block =
  | { kind: "heading"; text: string }
  | { kind: "list"; items: string[] }
  | { kind: "paragraph"; text: string };

function parse(text: string): Block[] {
  const blocks: Block[] = [];
  let paragraph: string[] = [];
  let list: string[] | null = null;

  const flush = () => {
    if (paragraph.length) {
      blocks.push({ kind: "paragraph", text: paragraph.join(" ") });
      paragraph = [];
    }
    if (list) {
      blocks.push({ kind: "list", items: list });
      list = null;
    }
  };

  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) {
      flush();
      continue;
    }
    const heading = /^#{1,6}\s+(.+)$/.exec(line);
    if (heading) {
      flush();
      blocks.push({ kind: "heading", text: heading[1] });
      continue;
    }
    const item = /^[-*+]\s+(.+)$/.exec(line);
    if (item) {
      if (paragraph.length) {
        blocks.push({ kind: "paragraph", text: paragraph.join(" ") });
        paragraph = [];
      }
      (list ??= []).push(item[1]);
      continue;
    }
    if (list) {
      blocks.push({ kind: "list", items: list });
      list = null;
    }
    paragraph.push(line);
  }
  flush();
  return blocks;
}

function plain(text: string, keyPrefix: string): ReactNode[] {
  return text
    .split(/([0-9a-fA-F]{64})/g)
    .filter(Boolean)
    .map((part, i) =>
      /^[0-9a-fA-F]{64}$/.test(part) ? (
        <code key={`${keyPrefix}-${i}`} className="release-hash">{part}</code>
      ) : (
        <Fragment key={`${keyPrefix}-${i}`}>{part}</Fragment>
      )
    );
}

function inline(text: string, onLink: (url: string) => void, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  const pattern = /\*\*([^*]+)\*\*|`([^`]+)`|\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g;
  let last = 0;
  let index = 0;
  for (const match of text.matchAll(pattern)) {
    const at = match.index ?? 0;
    if (at > last) nodes.push(...plain(text.slice(last, at), `${keyPrefix}-${index++}`));
    if (match[1] !== undefined) {
      nodes.push(
        <strong key={`${keyPrefix}-${index++}`}>
          {inline(match[1], onLink, `${keyPrefix}-b${index}`)}
        </strong>
      );
    } else if (match[2] !== undefined) {
      nodes.push(<code key={`${keyPrefix}-${index++}`}>{match[2]}</code>);
    } else {
      const url = match[4];
      nodes.push(
        <a
          key={`${keyPrefix}-${index++}`}
          className="release-link"
          href={url}
          title={url}
          onClick={(event) => {
            event.preventDefault();
            onLink(url);
          }}
        >
          {match[3]}
          <ExternalLink size={12} aria-hidden="true" />
        </a>
      );
    }
    last = at + match[0].length;
  }
  if (last < text.length) nodes.push(...plain(text.slice(last), `${keyPrefix}-${index++}`));
  return nodes;
}

export function ReleaseNotes({ text, onLink }: Props) {
  const blocks = parse(text);
  return (
    <div className="release-notes">
      {blocks.map((block, index) => {
        const key = `block-${index}`;
        if (block.kind === "heading") {
          return <h3 key={key}>{inline(block.text, onLink, key)}</h3>;
        }
        if (block.kind === "list") {
          return (
            <ul key={key}>
              {block.items.map((item, i) => (
                <li key={i}>{inline(item, onLink, `${key}-${i}`)}</li>
              ))}
            </ul>
          );
        }
        return <p key={key}>{inline(block.text, onLink, key)}</p>;
      })}
    </div>
  );
}
