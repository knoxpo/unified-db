import { useEffect, useRef, useState, type ReactNode } from "react";
import { authRequest, setCsrf } from "./hosted-auth";
import { actionInspector, setWorkspaceContext } from "./native";
import { HostedWorkspace } from "./HostedWorkspace";
import "./hosted.css";
type User = {
  id: string;
  username: string;
  admin: boolean;
  disabled: boolean;
  must_change: boolean;
};
export function HostedGate({ children }: { children: ReactNode }) {
  const [user, setUser] = useState<User | null>();
  const currentUser = useRef(user);
  const panelElement = useRef<HTMLElement>(null);
  currentUser.current = user;
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [nextPassword, setNextPassword] = useState("");
  const [panel, setPanel] = useState<"password" | "accounts">();
  const [users, setUsers] = useState<User[]>([]);
  const [newAdmin, setNewAdmin] = useState(false);
  useEffect(() => {
    if (!panel) return;
    const previous = document.activeElement as HTMLElement | null;
    panelElement.current?.querySelector<HTMLElement>("button,input")?.focus();
    return () => previous?.focus();
  }, [panel]);
  const clear = () => {
    actionInspector.clear();
    setWorkspaceContext({
      connection: "default",
      database: "default",
      namespace: "public",
    });
    setUser(null);
    setCsrf("");
    setPassword("");
    setNextPassword("");
    setUsername("");
    setPanel(undefined);
    setUsers([]);
  };
  useEffect(() => {
    void authRequest("/api/auth/session")
      .then((value) => {
        setCsrf(value.csrf);
        setUser(value.user);
      })
      .catch(clear);
    const ended = () => {
      clear();
      setError(
        "Your session ended. Sign in again; reconcile pending request IDs before retrying writes.",
      );
    };
    window.addEventListener("studio-session-ended", ended);
    const timer = setInterval(() => {
      void authRequest("/api/auth/session")
        .then((value) => {
          if (currentUser.current && currentUser.current.id !== value.user.id)
            ended();
        })
        .catch(ended);
    }, 30_000);
    return () => {
      window.removeEventListener("studio-session-ended", ended);
      clearInterval(timer);
    };
  }, []);
  async function work(operation: () => Promise<void>) {
    setBusy(true);
    setError("");
    try {
      await operation();
    } catch (error) {
      setError(String(error));
    } finally {
      setBusy(false);
    }
  }
  async function listUsers() {
    const value = await authRequest("/api/accounts", { action: "users" });
    setUsers(value.users);
  }
  const passwordForm = (changing: boolean) => (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        void work(async () => {
          if (changing) {
            await authRequest("/api/auth/password", {
              current_password: password,
              password: nextPassword,
            });
            clear();
            setError("Password changed. Sign in with your new password.");
          } else {
            const value = await authRequest("/api/auth/login", {
              username,
              password,
            });
            setCsrf(value.csrf);
            setUser(value.user);
            setPassword("");
            setUsername("");
          }
        });
      }}
    >
      {!changing && (
        <label>
          Username
          <input
            autoComplete="username"
            required
            maxLength={64}
            value={username}
            onChange={(e) => setUsername(e.target.value)}
          />
        </label>
      )}
      <label>
        {changing ? "Current password" : "Password"}
        <input
          type="password"
          autoComplete="current-password"
          required
          maxLength={256}
          value={password}
          onChange={(e) => setPassword(e.target.value)}
        />
      </label>
      {changing && (
        <label>
          New password
          <input
            type="password"
            autoComplete="new-password"
            required
            minLength={12}
            maxLength={256}
            value={nextPassword}
            onChange={(e) => setNextPassword(e.target.value)}
          />
        </label>
      )}
      <button className="button primary" disabled={busy}>
        {changing ? "Change password and sign out" : "Sign in"}
      </button>
    </form>
  );
  if (user === undefined)
    return <main className="hosted-login">Loading Studio…</main>;
  if (!user || user.must_change)
    return (
      <main className="hosted-login">
        <section className="hosted-card">
          <h1>Unified Studio</h1>
          <p>
            {user
              ? "Choose a new password before connecting to a database."
              : "Sign in to manage your private database connections."}
          </p>
          {error && <p role="alert">{error}</p>}
          {passwordForm(!!user)}
          {user && (
            <button
              className="button"
              disabled={busy}
              onClick={() =>
                void work(async () => {
                  await authRequest("/api/auth/logout", {});
                  clear();
                })
              }
            >
              Sign out
            </button>
          )}
        </section>
      </main>
    );
  return (
    <div className="hosted-shell">
      <header className="hosted-toolbar">
        <strong>Unified Studio</strong>
        <span>{user.username}</span>
        <button
          className="button compact"
          disabled={busy}
          onClick={() => {
            setPanel("password");
            setPassword("");
            setNextPassword("");
          }}
        >
          Change password
        </button>
        {user.admin && (
          <button
            className="button compact"
            disabled={busy}
            onClick={() =>
              void work(async () => {
                setPanel("accounts");
                await listUsers();
              })
            }
          >
            Users
          </button>
        )}
        <button
          className="button compact"
          disabled={busy}
          onClick={() =>
            void work(async () => {
              await authRequest("/api/auth/logout", {});
              clear();
            })
          }
        >
          Sign out
        </button>
      </header>
      <div className="hosted-workbench">
        <HostedWorkspace>{children}</HostedWorkspace>
      </div>
      {panel && (
        <div className="hosted-overlay">
          <section
            className="hosted-card"
            ref={panelElement}
            onKeyDown={(event) => {
              if (event.key === "Escape" && !busy) {
                setPanel(undefined);
                setPassword("");
                setNextPassword("");
              }
              if (event.key !== "Tab") return;
              const controls = [
                ...event.currentTarget.querySelectorAll<HTMLElement>(
                  "button:not([disabled]),input:not([disabled])",
                ),
              ];
              const first = controls[0],
                last = controls.at(-1);
              if (event.shiftKey && document.activeElement === first) {
                event.preventDefault();
                last?.focus();
              } else if (!event.shiftKey && document.activeElement === last) {
                event.preventDefault();
                first?.focus();
              }
            }}
            role="dialog"
            aria-modal="true"
            aria-label={
              panel === "accounts" ? "Studio users" : "Change password"
            }
          >
            <button
              className="button compact"
              disabled={busy}
              onClick={() => {
                setPanel(undefined);
                setPassword("");
                setNextPassword("");
              }}
            >
              Close
            </button>
            <h2>{panel === "accounts" ? "Studio users" : "Change password"}</h2>
            {error && <p role="alert">{error}</p>}
            {panel === "password" ? (
              passwordForm(true)
            ) : (
              <>
                <p>
                  Users have private connections. Studio administration does not
                  grant database privileges.
                </p>
                <form
                  onSubmit={(event) => {
                    event.preventDefault();
                    void work(async () => {
                      await authRequest("/api/accounts", {
                        action: "create_user",
                        username,
                        password: nextPassword,
                        admin: newAdmin,
                      });
                      setUsername("");
                      setNextPassword("");
                      await listUsers();
                    });
                  }}
                >
                  <label>
                    New username
                    <input
                      required
                      maxLength={64}
                      value={username}
                      onChange={(e) => setUsername(e.target.value)}
                    />
                  </label>
                  <label>
                    Temporary password
                    <input
                      type="password"
                      required
                      minLength={12}
                      maxLength={256}
                      autoComplete="new-password"
                      value={nextPassword}
                      onChange={(e) => setNextPassword(e.target.value)}
                    />
                  </label>
                  <label>
                    <input
                      type="checkbox"
                      checked={newAdmin}
                      onChange={(e) => setNewAdmin(e.target.checked)}
                    />{" "}
                    Studio administrator
                  </label>
                  <button className="button primary" disabled={busy}>
                    Create user
                  </button>
                </form>
                <label>
                  Password for selected reset
                  <input
                    type="password"
                    autoComplete="new-password"
                    minLength={12}
                    maxLength={256}
                    value={password}
                    onChange={(e) => setPassword(e.target.value)}
                  />
                </label>
                <ul>
                  {users.map((entry) => (
                    <li key={entry.id}>
                      <strong>{entry.username}</strong> ·{" "}
                      {entry.admin ? "Administrator" : "User"} ·{" "}
                      {entry.disabled ? "Disabled" : "Active"}
                      <div>
                        <button
                          className="button compact"
                          disabled={busy || password.length < 12}
                          onClick={() =>
                            void work(async () => {
                              await authRequest("/api/accounts", {
                                action: "reset_user",
                                user_id: entry.id,
                                password,
                              });
                              setPassword("");
                              if (entry.id === user.id) clear();
                              else await listUsers();
                            })
                          }
                        >
                          Reset password
                        </button>
                        <button
                          className="button compact"
                          disabled={busy}
                          onClick={() =>
                            void work(async () => {
                              await authRequest("/api/accounts", {
                                action: "disable_user",
                                user_id: entry.id,
                                disabled: !entry.disabled,
                              });
                              if (entry.id === user.id) clear();
                              else await listUsers();
                            })
                          }
                        >
                          {entry.disabled ? "Enable" : "Disable"}
                        </button>
                      </div>
                    </li>
                  ))}
                </ul>
              </>
            )}
          </section>
        </div>
      )}
    </div>
  );
}
