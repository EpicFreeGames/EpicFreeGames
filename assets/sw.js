"use strict";

self.addEventListener("install", (event) => {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener("activate", (event) => {
  event.waitUntil(clients.claim());
});

self.addEventListener("push", (event) => {
  if (!event.data) return;
  event.waitUntil((async () => {
    let message;
    try {
      message = event.data.json();
    } catch {
      message = {
        title: "EpicFreeGames",
        body: event.data.text() || "New notification",
        url: "/",
      };
    }
    await self.registration.showNotification(
      message.title || "EpicFreeGames",
      {
        body: message.body || "",
        icon: "/icon-192.png",
        badge: "/icon-192.png",
        tag: message.tag,
        data: { path: message.url || "/" },
      },
    );
  })());
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  event.waitUntil((async () => {
    const target = new URL(
      event.notification.data?.path || "/",
      self.location.origin,
    );
    if (target.origin !== self.location.origin) return;
    const windows = await clients.matchAll({
      type: "window",
      includeUncontrolled: true,
    });
    for (const window of windows) {
      if (new URL(window.url).origin === self.location.origin) {
        if (window.url === target.href) {
          return window.focus();
        }
        try {
          const navigated = await window.navigate(target.href);
          return (navigated ?? window).focus();
        } catch {
          return clients.openWindow(target.href);
        }
      }
    }
    return clients.openWindow(target.href);
  })());
});

self.addEventListener("pushsubscriptionchange", (event) => {
  event.waitUntil((async () => {
    const options = event.oldSubscription?.options;
    if (!options?.applicationServerKey) return;
    const subscription = await self.registration.pushManager.subscribe(options);
    const json = subscription.toJSON();
    await fetch("/push/subscribe", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        endpoint: json.endpoint,
        p256dh: json.keys.p256dh,
        auth: json.keys.auth,
      }),
    });
  })());
});
