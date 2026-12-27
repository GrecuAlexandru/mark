const $ = (selector) => document.querySelector(selector);
const { urls, ids, title, evidence, attached } = await window.markConfig();
document.title = "Mark · " + title;
$("h1").textContent = title;
$("h1").title = title;
const dialog = $("dialog");
const attach = $("#attach");
attach.hidden = !evidence;
const showAttachment = (on) => {
  attach.ariaPressed = String(on);
  attach.textContent = on ? "Detach view" : "Attach view";
};
showAttachment(attached);
attach.onclick = async () => {
  const on = attach.ariaPressed !== "true";
  attach.disabled = true;
  try {
    await window.markAttach(on);
    showAttachment(on);
    status(on ? "View attached for the next agent follow-up on this version." : idleMessage);
  } catch {
    status("Capture failed. Try a smaller window.");
  } finally {
    attach.disabled = false;
  }
};
const pin = $("#pin");
const idleMessage =
  ids[0] === ids[1]
    ? "Same source snapshot on both sides. Compare independent states."
    : "Each preview responds independently.";
const status = (message) => {
  $("#status").textContent = message;
};
let selected;

function arm(on, keyboard = false) {
  pin.ariaPressed = String(on);
  for (const frame of document.querySelectorAll("iframe")) frame.inert = on;
  for (const target of document.querySelectorAll(".target"))
    target.hidden = !on;
  status(
    on
      ? "Click or press Enter to pin. Arrows move, Shift speeds up, Tab switches, Esc cancels."
      : idleMessage,
  );
  if (on && keyboard) {
    const first =
      $("#B").style.order && !$("#B").hidden
        ? $("#B")
        : $("section:not([hidden])");
    first.querySelector(".target").focus({ preventScroll: true });
  }
}

const arrows = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};
const clamp = (point, extent) =>
  Math.max(0, Math.min(Math.floor(point), extent - 1));
for (const [i, side] of ["A", "B"].entries()) {
  const panel = $("template").content.firstElementChild.cloneNode(true);
  panel.id = side;
  const revision = ids[i].slice(0, 10);
  panel.setAttribute("aria-label", "Revision " + side);
  panel.querySelector("b").textContent = side;
  panel.querySelector(".revision").textContent = i ? "Candidate" : "Baseline";
  panel.querySelector("code").textContent = revision;
  panel.querySelector("code").title = ids[i];
  const frame = panel.querySelector("iframe");
  frame.title = "Revision " + side;
  frame.src = urls[i];
  $("main").append(panel);

  const scroller = panel.querySelector(".scroller");
  const target = panel.querySelector(".target");
  const size = panel.querySelector("small");
  size.id = side + "-size";
  target.setAttribute("aria-describedby", size.id + " status");
  let x, y;

  function aim(nextX, nextY) {
    x = clamp(nextX, frame.clientWidth);
    y = clamp(nextY, frame.clientHeight);
    target.style.setProperty("--x", x + "px");
    target.style.setProperty("--y", y + "px");
    size.textContent = x + ", " + y + " px";
  }
  function dimensions() {
    size.textContent = frame.clientWidth + " × " + frame.clientHeight;
  }
  new ResizeObserver(() => {
    if (target === document.activeElement) aim(x, y);
    else dimensions();
  }).observe(frame);
  target.onfocus = () => {
    // When the preset viewport is wider than its pane, start on the visible part.
    aim(
      scroller.scrollLeft +
        Math.min(scroller.clientWidth, frame.clientWidth) / 2,
      frame.clientHeight / 2,
    );
  };
  target.onblur = () => {
    delete target.dataset.aiming;
    dimensions();
  };
  target.onkeydown = (event) => {
    const delta = arrows[event.key];
    if (!delta || event.altKey || event.metaKey || event.ctrlKey) return;
    event.preventDefault();
    target.dataset.aiming = "";
    const step = event.shiftKey ? 10 : 1;
    aim(x + delta[0] * step, y + delta[1] * step);
    if (x < scroller.scrollLeft + 16) scroller.scrollLeft = x - 16;
    else if (x > scroller.scrollLeft + scroller.clientWidth - 16)
      scroller.scrollLeft = x + 16 - scroller.clientWidth;
  };
  target.onclick = async (event) => {
    if (event.detail) {
      const bounds = frame.getBoundingClientRect();
      aim(event.clientX - bounds.left, event.clientY - bounds.top);
    }
    arm(false);
    pin.disabled = true;
    try {
      selected = await window.markInspect({ side, x, y });
    } catch {
      status("Could not inspect this point. Check the preview and try again.");
      return;
    } finally {
      pin.disabled = false;
      pin.focus({ preventScroll: true });
    }
    $("#note-title").textContent = "Note on " + side + "  ·  " + revision;
    $("#point").textContent = selected.element + "  ·  " + x + ", " + y;
    dialog.showModal();
  };
}
$("#cancel").onclick = () => dialog.close();
$("form").onsubmit = async (event) => {
  event.preventDefault();
  const text = $("textarea").value.trim();
  if (!text) {
    $("textarea").focus();
    return;
  }
  const save = $("button[type=submit]");
  save.disabled = true;
  try {
    await window.markNote({ ...selected, text });
    dialog.close();
    $("textarea").value = "";
    status("Note saved to " + selected.side + " in Mark.");
  } catch {
    $("#point").textContent = "Unable to save. Copy your note before closing.";
  } finally {
    save.disabled = false;
  }
};
pin.onclick = (event) => arm(pin.ariaPressed !== "true", event.detail === 0);
window.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && pin.ariaPressed === "true") {
    arm(false);
    pin.focus();
  }
});
$("#swap").onclick = () => {
  $("#B").style.order = $("#B").style.order ? "" : "-1";
};
for (const button of document.querySelectorAll("[data-view]")) {
  button.onclick = () => {
    const view = button.dataset.view;
    for (const other of document.querySelectorAll("[data-view]"))
      other.ariaPressed = String(button === other);
    for (const panel of document.querySelectorAll("section"))
      panel.hidden = !["both", panel.id].includes(view);
    $("#swap").disabled = view !== "both";
  };
}
$("#width").onchange = (e) => {
  for (const surface of document.querySelectorAll(".surface")) {
    surface.style.width = e.target.value ? e.target.value + "px" : "";
  }
};
const media = [$("#theme"), $("#motion")];
for (const button of media) {
  button.onclick = async () => {
    button.ariaPressed = String(button.ariaPressed !== "true");
    for (const control of [...media, $("#reset")]) control.disabled = true;
    try {
      await window.markMedia(
        $("#theme").ariaPressed === "true",
        $("#motion").ariaPressed === "true",
      );
    } catch {
      status("Could not sync both previews. Reset and try again.");
    } finally {
      for (const control of [...media, $("#reset")]) control.disabled = false;
      if (document.activeElement === document.body) button.focus();
    }
  };
}
$("#reset").onclick = async () => {
  arm(false);
  attach.disabled = true;
  status("Reloading both previews…");
  for (const id of ["reset", "theme", "motion", "pin"])
    $("#" + id).disabled = true;
  try {
    await window.markReset();
    window.markReady();
    if (document.activeElement === document.body) $("#reset").focus();
  } catch {
    status("Reset failed. Close the review and try again.");
  }
};
window.markReady = () => {
  attach.disabled = false;
  status(idleMessage);
  for (const id of ["reset", "theme", "motion", "pin"])
    $("#" + id).disabled = false;
};
