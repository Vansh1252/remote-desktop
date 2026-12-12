import React from "react";
import ReactDOM from "react-dom/client";
// Shared tokens + base styles load first so component sheets (Viewer.css) can override them.
import "./App.css";
import App from "./App";

// A render crash must never leave a blank window (that would also hide the "being controlled" banner).
// Hosting lives in the Rust side, so reloading the UI doesn't stop a session.
class Boundary extends React.Component<{ children: React.ReactNode }, { err: string | null }> {
  state = { err: null as string | null };
  static getDerivedStateFromError(e: unknown) { return { err: e instanceof Error ? e.message : String(e) }; }
  render() {
    if (!this.state.err) return this.props.children;
    return (
      <div className="page" role="alert" style={{ padding: 32 }}>
        <h2>Something went wrong</h2>
        <p className="muted" style={{ margin: "8px 0 16px" }}>{this.state.err}</p>
        <button className="btn btn-primary" onClick={() => location.reload()}>Reload RemoteDesk</button>
      </div>
    );
  }
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <Boundary><App /></Boundary>
  </React.StrictMode>,
);
