import { UnstyledButton } from "@mantine/core";
import { useToasts } from "@/components/toastStore";
import { FLOAT_GAP, floatingClearance, useFloatingBars } from "@/shell/floatingBars";
import s from "./toastHost.module.css";

/**
 * Draws the app's toasts (`toastStore`): the short confirmations raised from anywhere — "Harga diperbarui", with
 * its "Urungkan" — at the foot of the screen, above any bar floating there. Mounted once, beside the app.
 *
 * A toast is a calm near-black pill; its action is a plain word in it. Pressing the action runs it and closes the
 * toast; the toast goes by itself after its time (`toastStore`).
 *
 * Screen readers hear each one as it comes, without focus leaving what the person is doing, through the page's one
 * polite live region. That region is drawn from the first render and stays, empty, between toasts: a live region
 * that arrives together with its words is not read reliably, which is what a toast drawn as its own region was.
 * The pills themselves are plain, so nothing is said twice. What already speaks for itself is not repeated here: a
 * failed load (`LoadError`) and a notification are alerts of their own.
 */
export function ToastHost() {
  const toasts = useToasts((st) => st.toasts);
  const dismiss = useToasts((st) => st.dismissToast);
  const said = useToasts((st) => st.said);
  const lift = floatingClearance(useFloatingBars((st) => st.heights));
  const region = (
    <div className={s.said} role="status" aria-live="polite" aria-atomic="true" data-announcer>
      {said ? <span key={said.id}>{said.text}</span> : null}
    </div>
  );
  if (!toasts.length) return region;
  return (
    <>
      {region}
      <div
        className={s.host}
        // Above a floating bar, and above the phone's tab bar when it shows (`--bb-tab-bar`).
        style={{
          bottom: `calc(${lift ? lift + FLOAT_GAP * 2 : FLOAT_GAP + 8}px + var(--bb-tab-bar, 0px))`,
        }}
        data-toast-host
      >
        {toasts.slice(-3).map((toast) => (
          <div key={toast.id} className={s.toast} data-toast>
            <span className={s.text}>{toast.text}</span>
            {toast.action ? (
              <UnstyledButton
                className={s.action}
                onClick={() => {
                  dismiss(toast.id);
                  toast.action?.run();
                }}
              >
                {toast.action.label}
              </UnstyledButton>
            ) : null}
          </div>
        ))}
      </div>
    </>
  );
}
