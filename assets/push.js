"use strict";

function decodeKey(value) {
  const padding = "=".repeat((4 - value.length % 4) % 4);
  const base64 = (value + padding).replaceAll("-", "+").replaceAll("_", "/");
  return Uint8Array.from(atob(base64), (character) => character.charCodeAt(0));
}

async function registration() {
  await navigator.serviceWorker.register("/sw.js", { scope: "/" });
  return navigator.serviceWorker.ready;
}

async function updatePushControls() {
  const button = document.querySelector("#push-toggle");
  if (!button) return;
  const testButton = document.querySelector("#push-test");
  const status = document.querySelector("#push-status");
  if (
    !("serviceWorker" in navigator) ||
    !("PushManager" in window) ||
    !("Notification" in window)
  ) {
    button.disabled = true;
    if (testButton) testButton.disabled = true;
    if (status) status.textContent = "Push notifications are not supported.";
    return;
  }

  try {
    const worker = await registration();
    const subscription = await worker.pushManager.getSubscription();
    button.disabled = false;
    button.textContent = subscription
      ? "Disable notifications"
      : "Enable notifications";
    if (testButton) testButton.disabled = !subscription;
  } catch (error) {
    button.disabled = true;
    if (testButton) testButton.disabled = true;
    if (status) {
      status.textContent = errorMessage(
        error,
        "Push notifications could not be set up.",
      );
    }
  }
}

async function togglePush(button) {
  const testButton = document.querySelector("#push-test");
  const status = document.querySelector("#push-status");
  button.disabled = true;
  if (testButton) testButton.disabled = true;
  status.textContent = "";
  try {
    const worker = await registration();
    const current = await worker.pushManager.getSubscription();
    if (current) {
      const response = await fetch("/push/unsubscribe", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ endpoint: current.endpoint }),
      });
      if (!response.ok) {
        throw new Error("The server could not remove the subscription.");
      }
      await current.unsubscribe();
      status.textContent = "Notifications disabled.";
    } else {
      const permission = await Notification.requestPermission();
      if (permission !== "granted") {
        throw new Error("Notification permission was not granted.");
      }
      const subscription = await worker.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: decodeKey(button.dataset.vapidPublicKey),
      });
      try {
        const json = subscription.toJSON();
        const response = await fetch("/push/subscribe", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            endpoint: json.endpoint,
            p256dh: json.keys.p256dh,
            auth: json.keys.auth,
          }),
        });
        if (!response.ok) {
          throw new Error("The server could not save the subscription.");
        }
      } catch (error) {
        await subscription.unsubscribe().catch(() => {});
        throw error;
      }
      status.textContent = "Notifications enabled.";
    }
  } catch (error) {
    status.textContent = errorMessage(
      error,
      "Notifications could not be changed.",
    );
  } finally {
    await updatePushControls();
  }
}

async function sendTestPush(button) {
  const toggleButton = document.querySelector("#push-toggle");
  const status = document.querySelector("#push-status");
  button.disabled = true;
  if (toggleButton) toggleButton.disabled = true;
  status.textContent = "Sending test notification…";
  try {
    const response = await fetch("/push/test", { method: "POST" });
    if (!response.ok) throw new Error("The test notification failed.");
    await response.json();
    status.textContent = "Test notification queued.";
  } catch (error) {
    status.textContent = errorMessage(error, "The test notification failed.");
  } finally {
    await updatePushControls();
  }
}

function errorMessage(error, fallback) {
  return error instanceof Error && error.message ? error.message : fallback;
}

document.addEventListener("click", (event) => {
  const button = event.target.closest("#push-toggle, #push-test");
  if (!button) return;
  if (button.id === "push-toggle") togglePush(button);
  if (button.id === "push-test") sendTestPush(button);
});

let controlsSync = null;
function syncPushControls() {
  if (controlsSync) return;
  controlsSync = updatePushControls().finally(() => {
    controlsSync = null;
  });
}

document.addEventListener("DOMContentLoaded", syncPushControls);
document.addEventListener("htmx:after:swap", syncPushControls);
