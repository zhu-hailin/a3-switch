import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { FeedbackProvider } from "./components/Feedback";
import { ActivityFeed } from "./components/ProviderActivity";
import "./styles.css";

function isEditable(target: EventTarget | null) {
  if (!(target instanceof Element)) return false;
  const editable = target.closest(
    "input, textarea, [contenteditable]:not([contenteditable='false'])"
  );
  return editable !== null;
}

function blockClipboard(event: Event) {
  if (!isEditable(event.target)) event.preventDefault();
}

for (const type of ["copy", "cut", "selectstart", "contextmenu", "dragstart"]) {
  document.addEventListener(type, blockClipboard, true);
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <ActivityFeed>
      <FeedbackProvider>
        <App />
      </FeedbackProvider>
    </ActivityFeed>
  </React.StrictMode>
);
