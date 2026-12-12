import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ActivityFeed } from "./components/ProviderActivity";
import "./styles.css";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <ActivityFeed>
      <App />
    </ActivityFeed>
  </React.StrictMode>
);
