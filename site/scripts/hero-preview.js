(() => {
  // Copy the visible code text, preserving whitespace and decoded HTML entities.
  const copyButtons = document.querySelectorAll(".copy-command-pill, [data-copy-code]");
  for (const btn of copyButtons) {
    let resetTimer;
    btn.addEventListener("click", async () => {
      if (btn.disabled) return;
      const badge = btn.querySelector("[data-copy-badge]");
      clearTimeout(resetTimer);
      btn.disabled = true;
      if (badge) badge.setAttribute("aria-live", "polite");
      try {
        const command = btn.hasAttribute("data-copy-code")
          ? btn.closest(".code-block")?.querySelector("pre code")?.textContent
          : btn.querySelector("code")?.textContent;
        if (command == null) throw new Error("Copy source unavailable");
        if (!navigator.clipboard?.writeText) throw new Error("Clipboard unavailable");
        await navigator.clipboard.writeText(command);
        if (badge) badge.textContent = "Copied ✓";
      } catch {
        if (badge) badge.textContent = "Copy failed";
      } finally {
        btn.disabled = false;
        resetTimer = setTimeout(() => {
          if (badge) badge.textContent = "Copy";
        }, 2000);
      }
    });
  }

})();
