// cronchk webapp script. The page works without it.
"use strict";

// The time in which a second submit of the same form is blocked.
const RESUBMIT_BLOCK_MS = 5000;

// Ask before a form with data-confirm is sent (such as a delete). Block a
// second submit for a short time, so that a double click sends the form one
// time. The buttons stay on: if the request does not complete, the user can
// send the form again after the block.
document.addEventListener("submit", (event) => {
  const form = event.target;
  if (!(form instanceof HTMLFormElement) || event.defaultPrevented) {
    return;
  }
  // A form that opens in another window leaves this page as it is. The
  // button can set the target too.
  const target = (event.submitter && event.submitter.formTarget) || form.getAttribute("target");
  if (target && target !== "_self") {
    return;
  }
  if (form.dataset.sending) {
    event.preventDefault();
    return;
  }
  const question = form.dataset.confirm;
  if (question && !window.confirm(question)) {
    event.preventDefault();
    return;
  }
  // Mark the form after all the listeners ran: a later listener can still
  // cancel the submit, and then the form must not be blocked.
  window.setTimeout(() => {
    if (event.defaultPrevented) {
      return;
    }
    form.dataset.sending = "1";
    window.setTimeout(() => {
      delete form.dataset.sending;
    }, RESUBMIT_BLOCK_MS);
  }, 0);
});

// A page from the back and forward cache keeps its data: clear the block.
window.addEventListener("pageshow", () => {
  for (const form of document.querySelectorAll("form[data-sending]")) {
    delete form.dataset.sending;
  }
});

// Reload a part of the page that has an id and data-refresh (seconds), such
// as the dashboard: fetch the page again and replace the part. Skip a turn
// while the page is hidden, a request is open, or the user selects text in
// the part. Keep the sideways scroll of each .table-scroll and the focus on a
// link. After a failed refresh, show the .stale-notice of the part. Stop when
// the session ends (the server sends a redirect to the log-in page) or the
// page is gone (404).
const refreshed = document.querySelector("[data-refresh][id]");
if (refreshed) {
  const id = refreshed.id;
  const seconds = Number(refreshed.dataset.refresh) || 10;
  let loading = false;

  // True while the user selects text that starts, ends or lies in the part.
  const selectingIn = (element) => {
    const selection = window.getSelection();
    return (
      Boolean(selection) &&
      !selection.isCollapsed &&
      (element.contains(selection.anchorNode) ||
        element.contains(selection.focusNode) ||
        selection.containsNode(element, true))
    );
  };

  // Show the "not current" notice of the part (if it has one).
  const markStale = () => {
    const notice = document.getElementById(id)?.querySelector(".stale-notice");
    if (notice) {
      notice.hidden = false;
    }
  };

  const replace = (current, fresh) => {
    if (current.innerHTML === fresh.innerHTML) {
      return;
    }
    const scrolls = Array.from(current.querySelectorAll(".table-scroll"), (box) => box.scrollLeft);
    const focused = current.contains(document.activeElement) ? document.activeElement : null;
    const focusedHref = focused && focused.getAttribute("href");
    current.replaceWith(fresh);
    fresh.querySelectorAll(".table-scroll").forEach((box, index) => {
      box.scrollLeft = scrolls[index] || 0;
    });
    if (focusedHref) {
      const again = Array.from(fresh.querySelectorAll("a[href]")).find(
        (link) => link.getAttribute("href") === focusedHref,
      );
      if (again) {
        again.focus({ preventScroll: true });
      }
    }
  };

  let timer = null;
  const stop = () => {
    window.clearInterval(timer);
    timer = null;
  };

  const refresh = async () => {
    const current = document.getElementById(id);
    if (timer === null || document.hidden || loading || !current || selectingIn(current)) {
      return;
    }
    loading = true;
    try {
      const response = await fetch(window.location.href, {
        credentials: "same-origin",
        headers: { Accept: "text/html" },
        // A request with no answer must not stop the later turns.
        signal: AbortSignal.timeout(2 * seconds * 1000),
      });
      // The session ended: the server sends the log-in page.
      if (response.redirected) {
        markStale();
        stop();
        return;
      }
      if (!response.ok) {
        markStale();
        // The page is gone (such as after the loss of the membership).
        if (response.status === 404) {
          stop();
        }
        return;
      }
      const page = new DOMParser().parseFromString(await response.text(), "text/html");
      const fresh = page.getElementById(id);
      if (!fresh) {
        // Another page (such as a proxy page) with no part to show.
        markStale();
        return;
      }
      // Check the page again: the user can start a selection during the
      // request.
      const now = document.getElementById(id);
      if (now && !selectingIn(now)) {
        replace(now, document.importNode(fresh, true));
      }
    } catch {
      // A network error or the time limit: keep the page, mark it, and try
      // again later.
      markStale();
    } finally {
      loading = false;
    }
  };

  timer = window.setInterval(refresh, seconds * 1000);
  // A page that shows again gets current data at once.
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      refresh();
    }
  });
}
