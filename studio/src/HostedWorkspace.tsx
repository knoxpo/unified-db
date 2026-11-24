import { useEffect, useState, type ReactNode } from "react";
import { Button } from "@ui-sdk/react/button";
import {
  connectionProfiles,
  getWorkspaceContext,
  setWorkspaceContext,
} from "./native";
import { WorkspaceSwitcher, type ConnectionProfile } from "./WorkspaceSwitcher";
export function HostedWorkspace({ children }: { children: ReactNode }) {
  const [profiles, setProfiles] = useState<ConnectionProfile[]>();
  const [revision, setRevision] = useState(0);
  const [error, setError] = useState("");
  useEffect(() => {
    let alive = true;
    const reload = () => {
      void connectionProfiles({ action: "list" })
        .then((value) => {
          if (!alive) return;
          const profiles: ConnectionProfile[] = value.connections;
          if (
            profiles.length &&
            !profiles.some((p) => p.id === getWorkspaceContext().connection)
          ) {
            const first = profiles[0]!;
            setWorkspaceContext({
              connection: first.id,
              database: first.default_database,
              namespace: first.default_namespace,
            });
          }
          setProfiles(profiles);
          setRevision(value.revision);
          setError("");
        })
        .catch((error) => {
          if (alive) setError(String(error));
        });
    };
    reload();
    window.addEventListener("studio-connections-changed", reload);
    return () => {
      alive = false;
      window.removeEventListener("studio-connections-changed", reload);
    };
  }, []);
  if (error)
    return (
      <main className="hosted-login">
        <section className="hosted-card">
          <p role="alert">{error}</p>
          <Button
            className="button"
            onClick={() =>
              window.dispatchEvent(new Event("studio-connections-changed"))
            }
          >
            Reload connections
          </Button>
        </section>
      </main>
    );
  if (!profiles)
    return <main className="hosted-login">Loading connections…</main>;
  if (profiles.length) return children;
  return (
    <main className="hosted-login">
      <section className="hosted-card">
        <h1>Add your first connection</h1>
        <p>
          Open connection settings, choose New, enter the database address and
          TLS name, and upload its client credentials. Studio does not start a
          database.
        </p>
        <WorkspaceSwitcher
          profiles={[]}
          revision={revision}
          context={getWorkspaceContext()}
          databases={[]}
          namespaces={[]}
          admin={false}
          busy={false}
          onSelect={setWorkspaceContext}
          manage={connectionProfiles}
          createDatabase={async () => {}}
          createNamespace={async () => {}}
        />
      </section>
    </main>
  );
}
