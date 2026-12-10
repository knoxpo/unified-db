import { useEffect, useState, type ReactNode } from "react";
import { Button } from "@ui-sdk/react/button";
import { Field, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import { getLaunchToken, setLaunchToken, studioFetch } from "./auth";
import "./gate.css";

// Checks a launch token and remembers it for this origin, so the bare
// Studio URL keeps working in this browser without the token in the address.
async function unlock(token: string): Promise<string> {
  const response = await studioFetch("/api/unlock", {
    method: "POST",
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
  setLaunchToken(response.ok ? token : "");
  if (response.ok) return "";
  return ((await response.json().catch(() => ({}))).error ??
    "Studio is locked.") as string;
}

export function LocalGate({ children }: { children: ReactNode }) {
  const [state, setState] = useState<"checking" | "locked" | "open">(
    "checking",
  );
  const [error, setError] = useState("");
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    // The secret arrives in the address (--token) or, once, in the first page served.
    const handed = document.querySelector('meta[name="studio-launch"]');
    const fromUrl =
      location.hash.slice(1) || (handed?.getAttribute("content") ?? "");
    handed?.remove();
    const token = fromUrl || getLaunchToken();
    history.replaceState(null, "", location.pathname + location.search);
    void unlock(token).then((failure) => {
      setError(fromUrl ? failure : "");
      setState(failure ? "locked" : "open");
    });
    const locked = () => {
      setError(
        "This Studio launch is locked. Start Studio again, or paste a URL printed by udb studio --token.",
      );
      setState("locked");
    };
    window.addEventListener("studio-locked", locked);
    return () => window.removeEventListener("studio-locked", locked);
  }, []);
  if (state === "checking")
    return <main className="hosted-login">Loading Studio…</main>;
  if (state === "open") return children;
  return (
    <main className="hosted-login">
      <section className="hosted-card">
        <h1>Unified Studio</h1>
        <p>
          Another browser opened this launch first, or Studio was restarted.
          Stop it and start it again to open it here. With{" "}
          <code>udb studio --token</code> the printed URL carries the secret:
          paste it, or just the part after #.
        </p>
        {error && <p role="alert">{error}</p>}
        <form
          onSubmit={(event) => {
            event.preventDefault();
            setBusy(true);
            const token = value.trim().split("#").pop() ?? "";
            void unlock(token).then((failure) => {
              setBusy(false);
              setError(failure);
              if (!failure) location.reload();
            });
          }}
        >
          <Field>
            <FieldLabel>Studio URL or token</FieldLabel>
            <Input
              value={value}
              onChange={(event) => setValue(event.currentTarget.value)}
              autoFocus
            />
          </Field>
          <Button className="button" type="submit" disabled={busy || !value}>
            Unlock
          </Button>
        </form>
      </section>
    </main>
  );
}
