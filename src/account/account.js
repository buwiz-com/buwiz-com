// Progressive enhancement for the account pages. Every page works
// without it: forms post as plain HTML forms. Loaded in <head> without
// `defer`, so the `js` class is on <html> before the first paint (the
// add-a-TIN steps would otherwise flash stacked), and the rest waits for
// the page.
document.documentElement.classList.add("js");
(() => {
  "use strict";
  const MAX_FILE_BYTES = 10 * 1024 * 1024;

  function ready() {
    for (const input of document.querySelectorAll("input[data-code]")) codeBoxes(input);
    for (const timer of document.querySelectorAll("[data-expires-at]")) codeTimer(timer);
    for (const person of document.querySelectorAll("[data-person]")) personBoxes(person);
    for (const form of document.querySelectorAll("form[data-addtin]")) addTin(form);
    for (const button of document.querySelectorAll("button[data-copy]")) copier(button);
    for (const widget of document.querySelectorAll("form .cf-turnstile")) humanCheck(widget.closest("form"));
    for (const page of document.querySelectorAll("[data-mail]")) mailPage(page);

    // Files chosen in a drop zone: show the name and size, flag big files.
    document.addEventListener("change", (event) => {
      const input = event.target;
      if (input.type === "file" && input.closest(".slot")) showFiles(input);
    });

    // Forms that end something ask first, in a dialog that matches the site
    // (never the browser's own confirm box). `data-confirm` is the question,
    // `data-confirm-detail` the line under it, `data-confirm-label` the
    // button, and `data-confirm-tone="danger"` paints that button red.
    let confirmBox = null;
    const askFirst = (form, submitter) => {
      if (!confirmBox) {
        confirmBox = document.createElement("dialog");
        confirmBox.className = "home confirm-dialog";
        confirmBox.setAttribute("aria-labelledby", "confirm-title");
        confirmBox.setAttribute("aria-describedby", "confirm-detail");
        confirmBox.innerHTML =
          '<form method="dialog" class="confirm-box">' +
          '<h2 class="confirm-title" id="confirm-title"></h2>' +
          '<p class="confirm-detail" id="confirm-detail"></p>' +
          '<div class="confirm-actions">' +
          '<button class="btn btn-ghost" value="cancel">Cancel</button>' +
          '<button class="btn btn-solid confirm-ok" value="ok"></button>' +
          "</div></form>";
        document.body.append(confirmBox);
        // A click on the backdrop cancels.
        confirmBox.addEventListener("click", (event) => {
          if (event.target === confirmBox) confirmBox.close("cancel");
        });
      }
      const data = form.dataset;
      confirmBox.querySelector(".confirm-title").textContent = data.confirm;
      const detail = confirmBox.querySelector(".confirm-detail");
      detail.textContent = data.confirmDetail || "";
      detail.hidden = !data.confirmDetail;
      const ok = confirmBox.querySelector(".confirm-ok");
      ok.textContent = data.confirmLabel || "Confirm";
      ok.classList.toggle("confirm-danger", data.confirmTone === "danger");
      confirmBox.returnValue = "cancel";
      confirmBox.onclose = () => {
        if (confirmBox.returnValue !== "ok") return;
        form.dataset.confirmed = "yes";
        if (form.requestSubmit) form.requestSubmit(submitter || undefined);
        else form.submit();
      };
      confirmBox.showModal();
      // The safe choice has focus, so Enter never destroys anything by accident.
      confirmBox.querySelector('[value="cancel"]').focus();
    };
    document.addEventListener("submit", (event) => {
      const form = event.target;
      if (!form.dataset || !form.dataset.confirm) return;
      if (form.dataset.confirmed === "yes") {
        delete form.dataset.confirmed;
        return;
      }
      // Browsers without <dialog> (none current) just send the form.
      if (typeof HTMLDialogElement !== "function") return;
      event.preventDefault();
      askFirst(form, event.submitter);
    });

    // The account menu closes on a click elsewhere or Escape.
    const closeMenus = (except) => {
      for (const menu of document.querySelectorAll("details.top-menu[open]")) {
        if (menu !== except) menu.open = false;
      }
    };
    document.addEventListener("click", (event) => closeMenus(event.target.closest("details.top-menu")));
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape") closeMenus(null);
    });
  }

  function sizeText(bytes) {
    return bytes >= 1024 * 1024 ? `${(bytes / 1024 / 1024).toFixed(1)} MB` : `${Math.max(1, Math.round(bytes / 1024))} KB`;
  }

  function showFiles(input) {
    const slot = input.closest(".slot");
    const files = Array.from(input.files);
    const tooBig = files.some((file) => file.size > MAX_FILE_BYTES);
    input.setCustomValidity(tooBig ? "Each file must be 10 MB or smaller." : "");
    slot.classList.toggle("has-file", files.length > 0 && !tooBig);
    slot.classList.toggle("too-big", tooBig);
    slot.querySelector("[data-file]").textContent = files.map((file) => `${file.name} · ${sizeText(file.size)}`).join(", ");
    slot.querySelector("[data-action]").textContent = files.length ? "Replace" : "Choose a file";
    if (tooBig) input.reportValidity();
  }

  // The sign-in code: one field becomes six boxes. Typing fills the next box,
  // a paste or the phone's code suggestion fills them all, and the form sends
  // itself once the sixth digit is in. The original field stays, hidden, and
  // carries the code.
  function codeBoxes(field) {
    const form = field.form;
    const boxes = document.createElement("div");
    boxes.className = "code-boxes";
    const cells = [];
    for (let index = 0; index < 6; index++) {
      const cell = document.createElement("input");
      cell.type = "text";
      cell.inputMode = "numeric";
      cell.className = "code-box";
      cell.autocomplete = index === 0 ? "one-time-code" : "off";
      cell.setAttribute("aria-label", `Digit ${index + 1}`);
      cells.push(cell);
      boxes.append(cell);
    }
    cells[0].id = field.id;
    field.id = `${field.id}-value`;
    field.required = false;
    field.tabIndex = -1;
    field.setAttribute("aria-hidden", "true");
    field.classList.add("visually-hidden");
    field.after(boxes);

    let sent = false;
    const sync = () => {
      const code = cells.map((cell) => cell.value).join("");
      field.value = code;
      cells.forEach((cell) => cell.classList.toggle("filled", cell.value !== ""));
      if (code.length === 6 && !sent) {
        sent = true;
        if (form.requestSubmit) form.requestSubmit();
        else form.submit();
      }
    };
    const fill = (start, text) => {
      const digits = text.replace(/\D/g, "");
      let index = start;
      for (const digit of digits) {
        if (index > 5) break;
        cells[index].value = digit;
        index++;
      }
      cells[Math.min(index, 5)].focus();
      sync();
    };
    cells.forEach((cell, index) => {
      cell.addEventListener("input", () => {
        const typed = cell.value;
        cell.value = "";
        if (typed.replace(/\D/g, "")) fill(index, typed);
        else sync();
      });
      cell.addEventListener("keydown", (event) => {
        if (event.key === "Backspace" && cell.value === "" && index > 0) {
          event.preventDefault();
          cells[index - 1].value = "";
          cells[index - 1].focus();
          sent = false;
          sync();
        } else if (event.key === "ArrowLeft" && index > 0) {
          cells[index - 1].focus();
        } else if (event.key === "ArrowRight" && index < 5) {
          cells[index + 1].focus();
        }
      });
      cell.addEventListener("paste", (event) => {
        event.preventDefault();
        fill(index, (event.clipboardData || window.clipboardData).getData("text"));
      });
      cell.addEventListener("focus", () => cell.select());
    });
    fill(0, field.value);
    cells[0].focus();
    const submit = form.querySelector(".auth-submit");
    if (submit) submit.hidden = true;
  }

  // The same words as code_timer_text in src/pages.rs.
  function timerText(seconds) {
    return seconds > 0 ? `Code expires in ${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}` : "Code expired";
  }

  // The code page's countdown, to the expiry the server rendered. Running
  // out is said once in the status line, and the resend link stands out.
  function codeTimer(timer) {
    const expiresAt = Number(timer.dataset.expiresAt);
    if (!expiresAt) return;
    const text = timer.querySelector("[data-timer-text]");
    const status = document.querySelector("[data-timer-status]");
    const resend = document.querySelector(".auth-resend");
    let clock = 0;
    const tick = () => {
      const seconds = Math.max(0, Math.floor((expiresAt - Date.now()) / 1000));
      text.textContent = timerText(seconds);
      if (seconds > 0) return;
      clearInterval(clock);
      timer.classList.add("expired");
      if (resend) resend.classList.add("due");
      if (status) status.textContent = "Code expired. Send a new one.";
    };
    clock = setInterval(tick, 1000);
    tick();
  }

  // The person's details: a middle name is needed until "no middle name" is
  // ticked, which switches its box off.
  function personBoxes(person) {
    const middle = person.querySelector("#middle_name");
    const none = person.querySelector('input[name="no_middle_name"]');
    const update = () => {
      middle.disabled = none.checked;
    };
    if (person.dataset.person === "needed" && !middle.dataset.required) middle.required = true;
    none.addEventListener("change", update);
    window.addEventListener("pageshow", update);
    update();
  }

  // Add a TIN: one step at a time, the TIN typed with dashes added, only the
  // picked kind's papers required, and a summary above the send button.
  function addTin(form) {
    const steps = Array.from(form.querySelectorAll(".addtin-step"));
    const tin = form.querySelector("[data-tin]");
    const branch = form.querySelector("#branch");
    const name = form.querySelector("#registered_name");
    const tinHelp = form.querySelector("[data-tin-help]");
    const summary = form.querySelector("[data-summary]");
    const send = form.querySelector("[data-send]");
    const sendLabel = form.querySelector("[data-send-label]");
    const kind = () => (form.querySelector('input[name="kind"]:checked') || {}).value || "personal";
    const other = () => `.for-${kind() === "personal" ? "business" : "personal"}`;
    let current = 0;

    const show = (index) => {
      current = Math.max(0, Math.min(index, steps.length - 1));
      steps.forEach((step, at) => step.classList.toggle("current", at === current));
      window.scrollTo({ top: 0 });
    };
    // Only fields that show count, so the other kind's papers never block.
    const stepIsValid = (step) => {
      for (const input of step.querySelectorAll("input, select, textarea")) {
        if (input.type === "hidden" || input.closest("[hidden]")) continue;
        if (getComputedStyle(input.closest(".for-personal, .for-business") || input).display === "none") continue;
        if (!input.checkValidity()) {
          input.reportValidity();
          return false;
        }
      }
      return true;
    };

    const digits = (value) => value.replace(/\D/g, "");
    const formatTin = () => {
      const before = digits(tin.value.slice(0, tin.selectionStart || 0)).length;
      let all = digits(tin.value);
      // A TIN pasted with its branch code: the rest goes to the branch field.
      if (all.length > 9) {
        const rest = all.slice(9);
        branch.value = rest.length === 3 ? `00${rest}` : rest.slice(0, 5);
        all = all.slice(0, 9);
      }
      const formatted = all.replace(/(\d{3})(?=\d)/g, "$1-");
      if (formatted !== tin.value) {
        tin.value = formatted;
        let caret = 0;
        for (let seen = 0; caret < formatted.length && seen < Math.min(before, 9); caret++) {
          if (/\d/.test(formatted[caret])) seen++;
        }
        tin.setSelectionRange(caret, caret);
      }
      const complete = all.length === 9;
      tin.setCustomValidity(complete ? "" : "Enter the 9 digits of the TIN.");
      tinHelp.textContent = complete ? `Typed ${all}. Dashes added for you.` : "Nine digits. Dashes are added for you.";
      tinHelp.classList.toggle("ok", complete);
    };

    const update = () => {
      for (const input of form.querySelectorAll("[data-required]")) {
        const only = input.closest(".for-personal, .for-business");
        input.required = !only || only.classList.contains(`for-${kind()}`);
      }
      const tinText = tin.value ? `${tin.value}-${digits(branch.value).padStart(5, "0") || "00000"}` : "—";
      for (const echo of form.querySelectorAll('[data-echo="tin"]')) echo.textContent = tinText;
      for (const echo of form.querySelectorAll('[data-echo="name"]')) echo.textContent = name.value.trim() || "—";
      const inputs = Array.from(form.querySelectorAll('input[type="file"]')).filter((input) => !input.closest(other()));
      const files = inputs.reduce((count, input) => count + input.files.length, 0);
      const label = kind() === "personal" ? "Personal" : "Business";
      const who = name.value.trim() || "Your TIN";
      summary.textContent = `${who} · ${label} · ${files === 1 ? "1 file" : `${files} files`} ready`;
      // The send button waits for the required papers and says how many
      // are still missing.
      const missing = inputs.filter((input) => input.required && input.files.length === 0).length;
      send.disabled = missing > 0;
      sendLabel.textContent = missing ? `Add ${missing} more ${missing === 1 ? "file" : "files"}` : "Send for review";
    };

    tin.addEventListener("input", () => {
      formatTin();
      update();
    });
    branch.addEventListener("input", () => {
      branch.value = digits(branch.value).slice(0, 5);
      update();
    });
    form.addEventListener("input", update);
    form.addEventListener("change", update);
    form.addEventListener("click", (event) => {
      if (event.target.closest("[data-next]") && stepIsValid(steps[current])) show(current + 1);
      else if (event.target.closest("[data-back]")) show(current - 1);
    });
    // Enter in a field moves on instead of sending half a form.
    form.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && event.target.tagName === "INPUT" && current < steps.length - 1) {
        event.preventDefault();
        if (stepIsValid(steps[current])) show(current + 1);
      }
    });

    // Papers of the other kind stay out of the upload, and "Skip for now"
    // sends none at all. It is never held back by missing files.
    form.addEventListener("submit", (event) => {
      const skip = event.submitter && event.submitter.hasAttribute("data-skip");
      const left = skip ? 'input[type="file"]' : `${other()} input[type="file"]`;
      for (const input of form.querySelectorAll(left)) input.disabled = true;
    });
    window.addEventListener("pageshow", () => {
      for (const input of form.querySelectorAll('input[type="file"]')) input.disabled = false;
    });

    for (const doc of form.querySelectorAll("[data-doc]")) docZone(doc);
    for (const chip of form.querySelectorAll("[data-chip]")) extraChip(chip);
    for (const button of form.querySelectorAll("[data-next], [data-back]")) button.hidden = false;
    form.classList.add("stepped");
    formatTin();
    update();
    show(0);
  }

  // A document on Add a TIN (doc_zone in src/pages/tins.rs): drop or pick a
  // file, check its type and size here, and show it as a tile with a
  // preview, Replace and Remove. The input keeps the files, so the form
  // posts them as before.
  const DOC_TYPES = {
    "application/pdf": "PDF",
    "image/jpeg": "JPG",
    "image/png": "PNG",
    "image/webp": "WEBP",
    "image/heic": "HEIC",
    "image/heif": "HEIC",
  };
  const DOC_EXTENSIONS = { pdf: "PDF", jpg: "JPG", jpeg: "JPG", png: "PNG", webp: "WEBP", heic: "HEIC", heif: "HEIC" };
  const MAX_SUPPORTING = 5;

  function docType(file) {
    return DOC_TYPES[file.type] || DOC_EXTENSIONS[(file.name.split(".").pop() || "").toLowerCase()] || "";
  }

  function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function iconElement(name) {
    const node = element("span", "icon", name);
    node.setAttribute("aria-hidden", "true");
    return node;
  }

  // Counts a PDF's pages from its page objects. Compressed object streams
  // hide them, so no count is fine too.
  async function pdfPages(file) {
    try {
      const text = await file.slice(0, MAX_FILE_BYTES).text();
      return (text.match(/\/Type\s*\/Page(?![a-z])/g) || []).length;
    } catch {
      return 0;
    }
  }

  function docZone(doc) {
    const zone = doc.querySelector("[data-zone]");
    const input = doc.querySelector('input[type="file"]');
    const list = doc.querySelector("[data-files]");
    const error = doc.querySelector("[data-error]");
    const title = doc.dataset.title;
    const multiple = doc.dataset.multiple === "true";
    const selfie = input.accept === "image/*";
    let files = [];
    let urls = [];
    let adding = false;

    const setFiles = (chosen) => {
      const transfer = new DataTransfer();
      for (const file of chosen) transfer.items.add(file);
      input.files = transfer.files;
    };
    const fail = (message) => {
      error.textContent = "";
      error.append(iconElement("error"), element("span", "", message));
      doc.classList.add("invalid");
    };
    const check = (chosen) => {
      if (multiple && chosen.length > MAX_SUPPORTING) return `Up to ${MAX_SUPPORTING} other papers, please.`;
      for (const file of chosen) {
        const type = docType(file);
        if (!type || (selfie && type === "PDF")) {
          return selfie
            ? `${file.name} isn't a photo. Use a JPG or PNG.`
            : `${file.name} can't be used. Send a JPG, PNG or PDF.`;
        }
        if (file.size > MAX_FILE_BYTES) return `${file.name} is ${sizeText(file.size)}. Files must be 10 MB or smaller.`;
      }
      return "";
    };
    // New files from the picker or a drop. A bad one leaves the old ones.
    const take = (chosen) => {
      if (!multiple) chosen = chosen.slice(0, 1);
      else if (adding) chosen = files.concat(chosen);
      adding = false;
      if (!chosen.length) return;
      const problem = check(chosen);
      if (problem) {
        setFiles(files);
        fail(problem);
        return;
      }
      files = chosen;
      setFiles(files);
      render();
      const first = list.querySelector("button");
      if (first) first.focus({ preventScroll: true });
    };
    const remove = (index) => {
      files = files.filter((_, at) => at !== index);
      setFiles(files);
      render();
      if (files.length) list.querySelector("button").focus({ preventScroll: true });
      else input.focus({ preventScroll: true });
    };

    const tile = (file, index) => {
      const type = docType(file);
      const row = element("div", "tile");
      const thumb = element("span", "tile-thumb");
      if (type === "PDF") {
        thumb.classList.add("pdf");
        thumb.append(iconElement("picture_as_pdf"), element("span", "tile-glyph", "PDF"));
      } else {
        const url = URL.createObjectURL(file);
        urls.push(url);
        const image = element("img");
        image.alt = "";
        image.src = url;
        // HEIC photos don't preview in most browsers.
        image.addEventListener("error", () => image.replaceWith(iconElement("image")));
        thumb.append(image);
      }
      const info = element("span", "tile-info");
      const name = element("span", "tile-name", file.name);
      name.title = file.name;
      const meta = element("span", "tile-meta");
      const detail = element("span", "", `${sizeText(file.size)} · ${type}`);
      meta.append(iconElement("check_circle"), detail);
      info.append(element("span", "tile-kind", title), name, meta);
      if (type === "PDF") {
        pdfPages(file).then((pages) => {
          if (pages) detail.textContent = `${sizeText(file.size)} · PDF, ${pages === 1 ? "1 page" : `${pages} pages`}`;
        });
      }
      const actions = element("span", "tile-actions");
      if (!multiple) {
        const replace = element("button", "tile-action", "Replace");
        replace.type = "button";
        replace.setAttribute("aria-label", `Replace ${title}: ${file.name}`);
        replace.addEventListener("click", () => input.click());
        actions.append(replace);
      }
      const drop = element("button", "tile-action quiet", "Remove");
      drop.type = "button";
      drop.setAttribute("aria-label", `Remove ${file.name}`);
      drop.addEventListener("click", () => remove(index));
      actions.append(drop);
      row.append(thumb, info, actions);
      return row;
    };

    const render = () => {
      for (const url of urls) URL.revokeObjectURL(url);
      urls = [];
      list.textContent = "";
      error.textContent = "";
      doc.classList.remove("invalid");
      files.forEach((file, index) => list.append(tile(file, index)));
      if (multiple && files.length && files.length < MAX_SUPPORTING) {
        const more = element("button", "tile-more");
        more.type = "button";
        more.append(iconElement("add"), element("span", "", "Add another file"));
        more.addEventListener("click", () => {
          adding = true;
          input.click();
        });
        list.append(more);
      }
      zone.classList.toggle("has-file", files.length > 0);
      // The hidden input stays out of the tab order behind a tile.
      input.tabIndex = files.length ? -1 : 0;
      doc.dispatchEvent(new CustomEvent("doc-files", { bubbles: true, detail: { files, urls } }));
      input.dispatchEvent(new Event("input", { bubbles: true }));
    };

    input.addEventListener("change", () => take(Array.from(input.files)));
    input.addEventListener("cancel", () => {
      adding = false;
    });

    // Drag and drop on the whole zone, empty or filled.
    let depth = 0;
    zone.addEventListener("dragenter", (event) => {
      if (!Array.from(event.dataTransfer.types).includes("Files")) return;
      event.preventDefault();
      depth++;
      zone.classList.add("drag");
    });
    zone.addEventListener("dragover", (event) => {
      if (!Array.from(event.dataTransfer.types).includes("Files")) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = "copy";
    });
    zone.addEventListener("dragleave", () => {
      depth = Math.max(0, depth - 1);
      if (!depth) zone.classList.remove("drag");
    });
    zone.addEventListener("drop", (event) => {
      event.preventDefault();
      depth = 0;
      zone.classList.remove("drag");
      adding = multiple && files.length > 0;
      take(Array.from(event.dataTransfer.files));
    });

    // The selfie: the camera on phones, or a photo already taken.
    for (const way of doc.querySelectorAll("[data-capture]")) {
      way.addEventListener("click", () => {
        if (way.dataset.capture) input.setAttribute("capture", way.dataset.capture);
        else input.removeAttribute("capture");
        input.click();
      });
    }
    if (doc.querySelector("[data-capture]")) input.removeAttribute("capture");
  }

  // An optional paper's chip opens its zone below the row; pressing it
  // again, or Cancel, closes the zone while it is empty.
  function extraChip(chip) {
    const panel = document.getElementById(chip.getAttribute("aria-controls"));
    const doc = panel.querySelector("[data-doc]");
    const tile = chip.querySelector(".extra-chip-tile");
    const badge = chip.querySelector("[data-badge]");
    const state = chip.querySelector("[data-chip-state]");
    let hasFile = false;

    const sync = () => {
      const open = panel.classList.contains("open");
      chip.setAttribute("aria-expanded", String(open));
      panel.inert = !open;
      badge.textContent = hasFile ? "check" : open ? "remove" : "add";
      chip.classList.toggle("has-file", hasFile);
      state.textContent = hasFile ? ", file added" : "";
    };
    const setOpen = (open) => {
      panel.classList.toggle("open", open);
      sync();
    };
    chip.addEventListener("click", () => {
      if (!panel.classList.contains("open")) {
        setOpen(true);
        const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
        setTimeout(() => panel.scrollIntoView({ block: "nearest", behavior: reduce ? "auto" : "smooth" }), reduce ? 0 : 200);
      } else if (!hasFile) {
        setOpen(false);
      } else {
        (panel.querySelector(".tile button") || chip).focus();
      }
    });
    panel.querySelector("[data-close]").addEventListener("click", () => {
      setOpen(false);
      chip.focus();
    });
    doc.addEventListener("doc-files", (event) => {
      const { files, urls } = event.detail;
      hasFile = files.length > 0;
      const old = tile.querySelector("img");
      if (old) old.remove();
      if (urls.length) {
        const image = element("img", "extra-chip-img");
        image.alt = "";
        image.src = urls[0];
        image.addEventListener("error", () => image.remove());
        tile.prepend(image);
      }
      sync();
    });
    sync();
  }

  // A form with Turnstile's widget (human_check in pages.rs) is posted once
  // the widget has put its token in it. A post made sooner (a quick Enter,
  // an autofill) waits for the token; after half a minute without one it
  // goes anyway, and the server says what is wrong.
  function humanCheck(form) {
    const checked = () => Boolean(form.querySelector('[name="cf-turnstile-response"]')?.value);
    let wait = 0;
    form.addEventListener("submit", (event) => {
      if (checked()) return;
      event.preventDefault();
      if (wait) return;
      const until = Date.now() + 30000;
      form.setAttribute("aria-busy", "true");
      wait = setInterval(() => {
        if (!checked() && Date.now() < until) return;
        clearInterval(wait);
        form.submit();
      }, 200);
    });
  }

  // A Copy button beside text to copy (the Linux install command), shown
  // only where the clipboard can be written; the text itself stays
  // selectable. The group's status line says what happened, aloud too.
  function copier(button) {
    if (!navigator.clipboard) return;
    button.hidden = false;
    const status = button.closest("[data-copy-group]").querySelector('[role="status"]');
    let clear = 0;
    button.addEventListener("click", () => {
      navigator.clipboard.writeText(button.dataset.copy).then(
        () => {
          status.textContent = button.dataset.copied || "Copied";
        },
        () => {
          status.textContent = "Could not copy; select the text instead";
        },
      );
      clearTimeout(clear);
      clear = setTimeout(() => {
        status.textContent = "";
      }, 4000);
    });
  }

  // Mail. Every link of the page works as a link; this loads the same
  // address and puts its parts in place, so the cards, the list and the
  // person's place in it stay. Where that fails, the link is followed.
  function mailPage(page) {
    const phone = window.matchMedia("(max-width: 639.98px)");
    const still = window.matchMedia("(prefers-reduced-motion: reduce)");
    const header = document.querySelector("header.top");
    const BOX_PARTS = ["top", "whose", "boxes", "list", "letter"];
    const part = (name, from = page) => from.querySelector(`[data-mail-part="${name}"]`);
    const cards = () => Array.from(page.querySelectorAll(".mail-card"));
    const cardLink = (card) => card.querySelector("a");
    const rows = () => page.querySelectorAll("a.mail-row");

    // The list a letter's address belongs to: the address without the letter.
    function listOf(address) {
      const url = new URL(address, window.location.href);
      url.hash = "";
      url.searchParams.delete("letter");
      url.searchParams.delete("original");
      return url.href;
    }
    const hasLetter = () => new URLSearchParams(window.location.search).has("letter");

    // What was asked for is gone: from here on the address is that of the list
    // on the screen, which a step back from a letter leads to.
    const gone = page.querySelector(".mail-lost[data-here]");
    if (gone) history.replaceState(null, "", gone.dataset.here);

    let turn = 0;
    // The list on the screen; none while the box of another card comes in.
    let shown = listOf(window.location.href);
    // Whether the next "popstate" is this page's own step back to its list.
    let closing = false;

    function setCurrent(links, current) {
      for (const link of links) {
        if (link === current) link.setAttribute("aria-current", "true");
        else link.removeAttribute("aria-current");
      }
    }

    function setCount(mark, count) {
      if (!(count > 0)) {
        mark.remove();
        return;
      }
      const short = count > 99 ? "99+" : String(count);
      mark.dataset.count = count;
      if (mark.children.length === 2) {
        mark.children[0].textContent = short;
        mark.children[1].textContent = ` ${count} new`;
      } else {
        mark.textContent = `${short} new`;
      }
    }

    // The numbers of new letters, as a page just loaded has them.
    function takeCounts(fresh) {
      const counts = new Map();
      for (const mark of fresh.querySelectorAll("[data-new-of]")) counts.set(mark.dataset.newOf, Number(mark.dataset.count));
      for (const mark of document.querySelectorAll("[data-new-of]")) setCount(mark, counts.get(mark.dataset.newOf) || 0);
    }

    const rowOf = (letter) => page.querySelector(`a[data-letter="${letter}"]`);

    function showRead(letter) {
      const row = rowOf(letter);
      if (!row) return;
      row.classList.remove("new");
      const word = row.querySelector("[data-new-word]");
      if (word) word.remove();
    }

    async function load(url, names) {
      turn += 1;
      const mine = turn;
      const response = await fetch(url, { credentials: "same-origin" });
      if (!response.ok || response.redirected) throw new Error("not the page");
      const fresh = new DOMParser().parseFromString(await response.text(), "text/html");
      if (mine !== turn) return false;
      const freshPage = fresh.querySelector("[data-mail]");
      if (!freshPage || !part("letter", freshPage)) throw new Error("not the page");
      for (const name of names) {
        const [old, next] = [part(name), part(name, freshPage)];
        if (!old || !next) continue;
        old.replaceWith(next);
        for (const button of next.querySelectorAll("button[data-copy]")) copier(button);
        wire(next);
      }
      if (names.includes("list")) shown = listOf(url);
      page.className = freshPage.className;
      takeCounts(fresh);
      settle();
      return true;
    }

    // On a phone an open letter covers the page, so nothing under it takes
    // focus.
    function settle() {
      const covered = phone.matches && page.classList.contains("mail-opened");
      for (const under of [header, ...["top", "deck", "whose", "boxes", "list"].map((name) => part(name))]) {
        if (under) under.inert = covered;
      }
      markSeen();
    }

    // The letter that opened by itself is read once it is on the screen:
    // never on a phone, where its column does not show.
    function markSeen() {
      const paper = page.querySelector(".mail-paper[data-unseen]");
      if (!paper || document.visibilityState !== "visible" || !paper.getClientRects().length) return;
      paper.removeAttribute("data-unseen");
      const { paper: letter, box } = paper.dataset;
      fetch("/mail/read", { method: "POST", credentials: "same-origin", body: new URLSearchParams({ letter }) }).then(
        (response) => {
          if (response.status !== 204) return;
          showRead(letter);
          for (const mark of document.querySelectorAll("[data-new-of]")) {
            if (mark.dataset.newOf === "all" || mark.dataset.newOf === box) setCount(mark, Number(mark.dataset.count) - 1);
          }
        },
        () => {},
      );
    }

    // The letter for an address, and its list where that is another one: the
    // letter after the last of a list stands in the next.
    function loadLetter(url) {
      return load(url, listOf(url) === shown ? ["letter"] : BOX_PARTS);
    }

    // The letter of the address is on the screen: its row is the open one,
    // and reading starts at its heading.
    function startLetter() {
      const letter = part("letter");
      const id = letter.querySelector(".mail-paper").dataset.paper;
      letter.scrollTop = 0;
      const lost = page.querySelector(".mail-lost");
      if (lost) lost.remove();
      showRead(id);
      setCurrent(rows(), rowOf(id));
      letter.querySelector("[data-mail-heading]").focus({ preventScroll: true });
    }

    // One step back in the browser leads from a letter to its list, however
    // many letters were read in between.
    function openLetter(url, next) {
      loadLetter(url).then(
        (done) => {
          if (!done) return;
          if (hasLetter()) history.replaceState(history.state, "", url);
          else history.pushState({ list: listOf(window.location.href) }, "", url);
          part("letter").classList.toggle("mail-still", next);
          startLetter();
        },
        () => window.location.assign(url),
      );
    }

    function closeLetter() {
      const letter = part("letter");
      const paper = letter && letter.querySelector(".mail-paper");
      if (!paper || !shown) return;
      const list = listOf(paper.querySelector("[data-mail-close]").href);
      if (history.state && history.state.list === list) {
        closing = true;
        history.back();
      } else {
        history.replaceState(null, "", list);
      }
      turn += 1;
      const row = rowOf(paper.dataset.paper);
      const nothing = element("div", "mail-nothing");
      const picture = element("span", "mail-nothing-picture");
      picture.append(iconElement("mail"));
      nothing.append(picture, element("p", "", "Pick a letter"));
      letter.className = "mail-letter no-letter";
      letter.replaceChildren(nothing);
      page.classList.remove("mail-opened");
      setCurrent(rows(), null);
      settle();
      if (row) row.focus({ preventScroll: phone.matches });
    }

    function showView(paper, view) {
      const original = view === "original";
      paper.classList.toggle("original", original);
      setCurrent(paper.querySelectorAll(".mail-views a"), paper.querySelector(`.mail-views a[data-view="${view}"]`));
      const other = paper.querySelector(original ? ".mail-hide" : ".mail-see");
      if (other.getClientRects().length) other.focus();
    }

    function toCard(card, behavior) {
      const strip = card.parentElement;
      const edge = parseFloat(getComputedStyle(strip).paddingLeft) || 0;
      const left = strip.scrollLeft + card.getBoundingClientRect().left - strip.getBoundingClientRect().left - edge;
      strip.scrollTo({ left, behavior });
    }

    function currentCard() {
      return cards().find((card) => cardLink(card).hasAttribute("aria-current"));
    }

    function markCard(card) {
      const all = cards();
      setCurrent(all.map(cardLink), cardLink(card));
      page.querySelectorAll(".mail-dots span").forEach((dot, at) => dot.classList.toggle("on", all[at] === card));
    }

    // The box of a card: its list takes the place of the one before, whose
    // letters take no more presses.
    function chooseCard(card) {
      const url = cardLink(card).href;
      markCard(card);
      shown = "";
      part("list").inert = true;
      load(url, BOX_PARTS).then(
        (done) => {
          if (!done) return;
          history.replaceState(null, "", url);
          const rank = page.querySelector("[data-mail-rank]");
          if (rank) rank.textContent = card.dataset.rank;
        },
        () => window.location.assign(url),
      );
    }

    function wireDeck(strip) {
      let resting = 0;
      strip.addEventListener("scroll", () => {
        clearTimeout(resting);
        resting = setTimeout(() => {
          if (!strip.getClientRects().length) return;
          const from = strip.getBoundingClientRect().left;
          const away = (card) => Math.abs(card.getBoundingClientRect().left - from - 14);
          const nearest = cards().reduce((best, card) => (away(card) < away(best) ? card : best));
          if (nearest !== currentCard()) chooseCard(nearest);
        }, 160);
      });
    }

    // Finding a TIN while typing, in the list that is already here.
    function wireShelf(shelf) {
      const field = shelf.querySelector('input[name="find"]');
      if (!field || field.defaultValue) return;
      field.form.addEventListener("submit", (event) => event.preventDefault());
      field.addEventListener("input", () => {
        const text = field.value.trim().toLowerCase();
        let found = 0;
        for (const group of shelf.querySelectorAll("[data-shelf-group]")) {
          let shown = 0;
          for (const row of group.querySelectorAll("li[data-find]")) {
            row.hidden = !row.dataset.find.includes(text);
            if (!row.hidden) shown += 1;
          }
          group.hidden = shown === 0;
          found += shown;
        }
        const all = shelf.querySelector("[data-shelf-all]");
        if (all) all.hidden = text !== "";
        shelf.querySelector("[data-shelf-none]").hidden = found > 0;
      });
    }

    // The field is focused while the press lasts: only then does an iPhone
    // bring its keyboard up.
    function wireSearch(search) {
      const field = search.querySelector('input[name="q"]');
      search.querySelector("summary").addEventListener("click", (event) => {
        event.preventDefault();
        search.open = !search.open;
        if (search.open) field.focus();
        else if (field.defaultValue) window.location.assign(search.dataset.clear);
      });
    }

    // What needs this script starts hidden.
    function wireButtons(buttons) {
      const print = buttons.querySelector("[data-mail-print]");
      const share = buttons.querySelector("[data-mail-share]");
      print.hidden = false;
      print.addEventListener("click", () => window.print());
      if (!navigator.share) return;
      share.hidden = false;
      buttons.classList.add("shares");
      share.addEventListener("click", () => {
        const text = buttons.closest(".mail-paper").querySelector("[data-mail-text]").textContent;
        navigator.share({ text }).catch(() => {});
      });
    }

    function wire(root) {
      for (const shelf of root.querySelectorAll("[data-shelf]")) wireShelf(shelf);
      for (const search of root.querySelectorAll(".mail-find")) wireSearch(search);
      for (const buttons of root.querySelectorAll(".mail-buttons")) wireButtons(buttons);
    }

    page.addEventListener("click", (event) => {
      if (event.defaultPrevented || event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      const link = event.target.closest("a");
      if (!link) return;
      const card = link.closest(".mail-card");
      if (link.matches("a.mail-row")) openLetter(link.href, false);
      else if (link.hasAttribute("data-mail-next")) openLetter(link.href, true);
      else if (link.hasAttribute("data-mail-close")) closeLetter();
      else if (link.dataset.view) showView(link.closest(".mail-paper"), link.dataset.view);
      else if (card) {
        toCard(card, still.matches ? "auto" : "smooth");
        if (card !== currentCard()) chooseCard(card);
      } else return;
      event.preventDefault();
    });

    // A press beside the list of boxes, or beside a phone's open letter,
    // closes it and does nothing else.
    document.addEventListener(
      "click",
      (event) => {
        const whose = part("whose");
        if (whose && whose.open && !whose.contains(event.target)) {
          whose.open = false;
          if (!phone.matches) return;
        } else if (phone.matches && page.classList.contains("mail-opened") && !part("letter").contains(event.target)) {
          closeLetter();
        } else return;
        event.preventDefault();
        event.stopPropagation();
      },
      true,
    );
    document.addEventListener(
      "keydown",
      (event) => {
        if (event.key !== "Escape" || document.querySelector("details.top-menu[open]")) return;
        const whose = part("whose");
        if (whose && whose.open) {
          whose.open = false;
          whose.querySelector("summary").focus();
        } else if (!event.target.matches("input")) closeLetter();
      },
      true,
    );
    // Back and forward. What is on the screen already stays: the list with
    // its place in it, and the focus goes where the person was.
    window.addEventListener("popstate", () => {
      if (closing) {
        closing = false;
        return;
      }
      const left = page.classList.contains("mail-opened") && page.querySelector(".mail-paper");
      loadLetter(window.location.href).then(
        (done) => {
          if (!done) return;
          const card = cards().find((card) => new URL(cardLink(card).href).pathname === window.location.pathname);
          if (card && card !== currentCard()) {
            markCard(card);
            toCard(card, "auto");
          }
          if (hasLetter()) {
            startLetter();
            return;
          }
          const paper = page.querySelector(".mail-paper");
          setCurrent(rows(), paper && rowOf(paper.dataset.paper));
          const row = left && rowOf(left.dataset.paper);
          if (row) row.focus({ preventScroll: phone.matches });
        },
        () => window.location.reload(),
      );
    });
    document.addEventListener("visibilitychange", markSeen);
    const resized = () => {
      settle();
      const card = currentCard();
      if (card && phone.matches) toCard(card, "auto");
    };
    phone.addEventListener("change", resized);

    wire(page);
    for (const strip of page.querySelectorAll(".mail-cards")) wireDeck(strip);
    resized();
    if (page.classList.contains("mail-opened")) {
      const heading = page.querySelector("[data-mail-heading]");
      if (heading) heading.focus({ preventScroll: true });
    }
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", ready);
  else ready();
})();
