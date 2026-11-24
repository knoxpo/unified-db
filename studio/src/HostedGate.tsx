import { useEffect, useRef, useState, type ReactNode } from "react";
import { Check } from "lucide-react";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import {
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogContent,
  DialogTitle,
} from "@ui-sdk/react/dialog";
import { Field, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import {
  PasswordInput,
  PasswordInputControl,
} from "@ui-sdk/react/password-input";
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
  currentUser.current = user;
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [nextPassword, setNextPassword] = useState("");
  const [panel, setPanel] = useState<"password" | "accounts">();
  const [users, setUsers] = useState<User[]>([]);
  const [newAdmin, setNewAdmin] = useState(false);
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
        <Field>
          <FieldLabel>Username</FieldLabel>
          <Input
            autoComplete="username"
            required
            maxLength={64}
            value={username}
            onChange={(e) => setUsername(e.currentTarget.value)}
          />
        </Field>
      )}
      <Field>
        <FieldLabel>{changing ? "Current password" : "Password"}</FieldLabel>
        <PasswordInput
          autoComplete="current-password"
          required
          value={password}
          onValueChange={setPassword}
        >
          <PasswordInputControl maxLength={256} />
        </PasswordInput>
      </Field>
      {changing && (
        <Field>
          <FieldLabel>New password</FieldLabel>
          <PasswordInput
            autoComplete="new-password"
            required
            value={nextPassword}
            onValueChange={setNextPassword}
          >
            <PasswordInputControl minLength={12} maxLength={256} />
          </PasswordInput>
        </Field>
      )}
      <Button type="submit" className="button primary" disabled={busy}>
        {changing ? "Change password and sign out" : "Sign in"}
      </Button>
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
            <Button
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
            </Button>
          )}
        </section>
      </main>
    );
  return (
    <div className="hosted-shell">
      <header className="hosted-toolbar">
        <strong>Unified Studio</strong>
        <span>{user.username}</span>
        <Button
          className="button compact"
          disabled={busy}
          onClick={() => {
            setPanel("password");
            setPassword("");
            setNextPassword("");
          }}
        >
          Change password
        </Button>
        {user.admin && (
          <Button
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
          </Button>
        )}
        <Button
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
        </Button>
      </header>
      <div className="hosted-workbench">
        <HostedWorkspace>{children}</HostedWorkspace>
      </div>
      {panel && (
        <Dialog
          open
          onOpenChange={(next) => {
            if (next) return;
            setPanel(undefined);
            setPassword("");
            setNextPassword("");
          }}
          dismissible={!busy}
          closeOnOutsidePress={false}
        >
          <DialogBackdrop className="ui-backdrop" />
          <DialogContent className="ui-dialog hosted-card">
            <DialogClose className="button compact" disabled={busy}>
              Close
            </DialogClose>
            <DialogTitle>
              {panel === "accounts" ? "Studio users" : "Change password"}
            </DialogTitle>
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
                  <Field>
                    <FieldLabel>New username</FieldLabel>
                    <Input
                      required
                      maxLength={64}
                      value={username}
                      onChange={(e) => setUsername(e.currentTarget.value)}
                    />
                  </Field>
                  <Field>
                    <FieldLabel>Temporary password</FieldLabel>
                    <PasswordInput
                      required
                      autoComplete="new-password"
                      value={nextPassword}
                      onValueChange={setNextPassword}
                    >
                      <PasswordInputControl minLength={12} maxLength={256} />
                    </PasswordInput>
                  </Field>
                  <label className="hosted-check">
                    <Checkbox
                      className="ui-checkbox"
                      checked={newAdmin}
                      onCheckedChange={(checked) =>
                        setNewAdmin(checked === true)
                      }
                    >
                      <CheckboxIndicator>
                        <Check size={12} aria-hidden="true" />
                      </CheckboxIndicator>
                    </Checkbox>
                    Studio administrator
                  </label>
                  <Button
                    type="submit"
                    className="button primary"
                    disabled={busy}
                  >
                    Create user
                  </Button>
                </form>
                <Field>
                  <FieldLabel>Password for selected reset</FieldLabel>
                  <PasswordInput
                    autoComplete="new-password"
                    value={password}
                    onValueChange={setPassword}
                  >
                    <PasswordInputControl minLength={12} maxLength={256} />
                  </PasswordInput>
                </Field>
                <ul>
                  {users.map((entry) => (
                    <li key={entry.id}>
                      <strong>{entry.username}</strong> ·{" "}
                      {entry.admin ? "Administrator" : "User"} ·{" "}
                      {entry.disabled ? "Disabled" : "Active"}
                      <div>
                        <Button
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
                        </Button>
                        <Button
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
                        </Button>
                      </div>
                    </li>
                  ))}
                </ul>
              </>
            )}
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}
