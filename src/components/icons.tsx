import { Box } from "lucide-react";

export function ProviderMark({ id }: { id: string }) {
  if (id !== "trae") return <Box size={16} aria-hidden="true" />;
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true" focusable="false">
      <path d="M13.235 5.829V4.332H2.758v5.987h1.496v1.496h8.981V5.828Zm-1.497 4.49H4.254V5.83h7.484v4.49Z" />
      <path d="M6.937 6.993 5.88 8.051 6.937 9.11 7.995 8.05 6.937 6.993ZM9.931 6.992 8.873 8.05 9.931 9.11 10.99 8.05 9.93 6.992Z" />
    </svg>
  );
}
