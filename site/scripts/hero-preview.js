(() => {
  // Copy the visible code text, preserving whitespace and decoded HTML entities.
  const copyButtons = document.querySelectorAll(".copy-command-pill, [data-copy-code]");
  for (const btn of copyButtons) {
    const block = btn.closest(".code-block");
    const status = document.createElement("p");
    status.className = "copy-status";
    status.setAttribute("aria-live", "polite");
    status.setAttribute("aria-atomic", "true");
    if (block) block.append(status);
    else btn.parentElement.after(status);
    let resetTimer;
    btn.addEventListener("click", async () => {
      if (btn.disabled) return;
      const badge = btn.querySelector("[data-copy-badge]");
      clearTimeout(resetTimer);
      btn.disabled = true;
      status.textContent = "";
      const command = (block ? block.querySelector("pre code") : btn.querySelector("code"))?.textContent;
      try {
        if (command == null) throw new Error("Copy source unavailable");
        if (!navigator.clipboard?.writeText) throw new Error("Clipboard unavailable");
        await navigator.clipboard.writeText(command);
        if (badge) badge.textContent = "Copied ✓";
        status.textContent = "Copied to clipboard.";
      } catch {
        if (badge) badge.textContent = "Copy failed";
        status.textContent = command == null ? "Copy source unavailable." : "Select the text and copy it manually.";
      } finally {
        btn.disabled = false;
        resetTimer = setTimeout(() => {
          if (badge) badge.textContent = "Copy";
        }, 2000);
      }
    });
  }

})();
