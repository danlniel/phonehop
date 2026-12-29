"use strict";
// Sends what was pressed and shows what comes back. phonehop decides everything; this file only
// keeps the focus in its place and asks again from time to time.

const main = document.querySelector("main");
// Of this tab only. A cookie would go to every other server on this computer, too.
let key = sessionStorage.getItem("key");
let seen = 0; // the HTML that is shown
let drawn = 0; // how often it was replaced
let step = -1; // the screen that it belongs to
let again = 1000;
let missed = 0;
let over = false;
let timer = 0;
let last = Promise.resolve();

async function post(path, body) {
  const headers = { "Content-Type": "application/json" };
  if (key) headers["X-Phonehop-Key"] = key;
  const answer = await fetch(path, {
    method: "POST",
    headers,
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(20000),
  });
  const json = (answer.headers.get("Content-Type") || "").startsWith("application/json");
  return { status: answer.status, data: json ? await answer.json() : null };
}

// The last words of the page: nothing is asked after them.
function end(title, text) {
  over = true;
  clearTimeout(timer);
  const h1 = document.createElement("h1");
  h1.id = "title";
  h1.tabIndex = -1;
  h1.textContent = title;
  const p = document.createElement("p");
  p.textContent = text;
  main.replaceChildren(h1, p);
  document.title = `${title} · phonehop`;
  h1.focus();
}

function draw(data) {
  const fresh = data.step !== step;
  step = data.step;
  again = data.again_ms;
  const had = main.contains(document.activeElement) ? document.activeElement.id : "";
  const news = data.html !== undefined;
  if (news) {
    seen = data.draw;
    drawn += 1;
    main.innerHTML = data.html; // phonehop has escaped every name in it
  }
  for (const [id, text] of Object.entries(data.live || {})) {
    const element = document.getElementById(id);
    if (!element) continue;
    if (element.tagName === "PROGRESS") element.value = Number(text);
    else if (element.textContent !== text) element.textContent = text;
  }
  if (news) {
    // After the texts: a screen reader reads what has the focus.
    const same = !fresh && had && document.getElementById(had);
    const next = same || main.querySelector("[data-focus]") || document.getElementById("title");
    if (fresh || had) next.focus({ preventScroll: Boolean(same) });
    if (fresh) scrollTo(0, 0);
  }
  document.title = data.title === "phonehop" ? data.title : `${data.title} · phonehop`;
}

// A box changes as soon as it is clicked. After a press that phonehop refused, or may not have
// got, the page may show a choice that phonehop does not have: the next answer brings the whole
// screen again. Not after a look that failed, so what somebody types stays.
function forget() {
  seen = 0;
  again = 1000;
}

// `at`: what `drawn` was at the click. The answer to an earlier request may have replaced the HTML
// since then, and nobody has pressed anything on the new one: such a press has seen nothing.
async function ask(path, body, at = drawn) {
  if (over) return;
  clearTimeout(timer);
  const pressed = path === "/api/do";
  try {
    const { status, data } = await post(path, { seen: at === drawn ? seen : 0, ...body });
    missed = 0;
    if (status === 403) {
      sessionStorage.removeItem("key");
      end("This page is closed", "Open the link that phonehop shows in the terminal.");
    } else if (data && data.ended) {
      end("phonehop has ended", "You can close this tab.");
    } else if (data) {
      draw(data);
    } else if (pressed) {
      forget();
    }
  } catch (error) {
    if (pressed) forget();
    // Too slow is not gone: the system may be asking whether phonehop may open a folder.
    if (error.name !== "TimeoutError") missed += 1;
    again = 1000;
    if (missed >= 3) {
      end(
        "phonehop has ended",
        "Start it again in the terminal: phonehop gui. If it still runs there, reload this page.",
      );
    }
  }
  if (over) return;
  // Nobody looks at a hidden page, but the title of its tab still counts up.
  const wait = document.hidden && again > 1000 ? 60000 : again;
  timer = setTimeout(look, wait);
}

// One after the other, in the order of the presses.
function queue(path, body, at) {
  last = last.then(() => ask(path, body, at));
}

function look() {
  queue("/api/screen", {});
}

function press(element, on) {
  const fields = {};
  for (const field of main.querySelectorAll("[name]")) fields[field.name] = field.value;
  const { act, id = "" } = element.dataset;
  // The step of now: a second click on the same button is meant for this screen, not the next.
  queue("/api/do", { step, act, id, on, fields }, drawn);
}

main.addEventListener("click", (event) => {
  const button = event.target.closest("button[data-act]");
  if (button) press(button, false);
});

main.addEventListener("change", (event) => {
  if (event.target.matches("input[type=checkbox][data-act]")) {
    press(event.target, event.target.checked);
  }
});

main.addEventListener("keydown", (event) => {
  const typing = event.target.matches("input[type=text], input[type=password]");
  if (event.key === "Enter" && typing && !event.repeat && !event.isComposing) {
    main.querySelector("button.main")?.click();
  }
});

document.addEventListener("visibilitychange", () => {
  if (!document.hidden && !over) look();
});

async function open() {
  const code = location.hash.slice(1);
  if (code) {
    // Out of the address bar, before anything else. The browser keeps the address that it opened
    // in its history all the same, code included; that code is worthless once phonehop ends.
    history.replaceState(null, "", "/");
    try {
      const { status, data } = await post("/api/open", { code });
      if (status === 200) {
        key = data.key;
        sessionStorage.setItem("key", key);
      }
    } catch {
      // `look` says it.
    }
  }
  if (key) look();
  else end("This page is closed", "Open the link that phonehop shows in the terminal.");
}

// The terminal's link, opened in a tab that has the page already.
addEventListener("hashchange", () => {
  if (location.hash.length > 1) location.reload();
});

open();
