(() => {
  const closedNodes = document.querySelectorAll("[data-teams-closed]");
  const openNodes = document.querySelectorAll("[data-teams-open]");
  if (!closedNodes.length && !openNodes.length) return;

  function apply(open) {
    closedNodes.forEach((el) => {
      el.hidden = open;
    });
    openNodes.forEach((el) => {
      el.hidden = !open;
    });
  }

  fetch("/api/auth/config", { credentials: "same-origin" })
    .then((response) => (response.ok ? response.json() : null))
    .then((config) => {
      if (config && config.signup_enabled === true) apply(true);
    })
    .catch(() => {});
})();
