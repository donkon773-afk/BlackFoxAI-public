// Страница приглашения (Bastion Э7). Код приходит в части адреса после # — она не уходит на сервер и не попадает в журналы.
"use strict";
(function () {
  const $ = (id) => document.getElementById(id);
  let code = "", registration = false;
  try { code = decodeURIComponent((location.hash || "").slice(1)); } catch { /* malformed link */ }
  const ROLE = { user: "пользователь", admin: "администратор", super_admin: "супер-админ", dev_admin: "DevAdmin" };

  async function post(path, body) {
    const headers = { "Content-Type": "application/json" };
    try {
      let id = localStorage.getItem("bf.client.id");
      if (!id) {
        id = (crypto.randomUUID ? crypto.randomUUID() : Math.random().toString(36).slice(2)).replace(/-/g, "").slice(0, 16);
        localStorage.setItem("bf.client.id", id);
      }
      headers["X-BF-Client-Id"] = id;
    } catch { /* registration also works with browser storage disabled */ }
    const r = await fetch(path, { method: "POST", headers, body: JSON.stringify(body), credentials: "omit" });
    let data = {};
    try { data = await r.json(); } catch (e) { /* не JSON — покажем общий текст */ }
    if (!r.ok) throw new Error(data.error || "Хаб ответил ошибкой " + r.status);
    return data;
  }

  async function start() {
    if (!code) { $("lead").textContent = "В ссылке нет кода приглашения. Попросите владельца хаба прислать ссылку заново."; return; }
    try {
      const info = await post("/api/users/invite_info", { code });
      history.replaceState(null, "", location.pathname);          // код убираем из адресной строки и истории
      registration = info.registration === true;
      $("registration").hidden = $("registration").disabled = !registration;
      if (registration) {
        for (const id of ["login", "activation", "gender", "age"]) $(id).required = true;
        $("go").textContent = "Далее";
      }
      $("lead").textContent = registration
        ? "Кодовое имя: «" + info.name + "». Роль после подтверждения: " + (ROLE[info.role] || info.role) + ". Логин видят супер-админ и DevAdmin. Переписку можно открыть в журнале после проверки пароля администратора."
        : info.reset
        ? "Новый пароль для учётной записи «" + info.name + "»."
        : "Вас пригласили на хаб. Имя для входа: «" + info.name + "», роль: " + (ROLE[info.role] || info.role) + ". Придумайте пароль.";
      $("hint").textContent = "Не короче " + (info.role === "user" ? 6 : 8) + " символов. Пароль знаете только вы — хаб хранит его хэш.";
      $("form").hidden = false;
      $(registration ? "login" : "pw").focus();
    } catch (e) { $("lead").textContent = ""; $("err").textContent = e.message; }
  }

  $("form").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    $("err").textContent = "";
    if ($("pw").value !== $("pw2").value) { $("err").textContent = "Пароли не совпадают"; return; }
    $("go").disabled = true;
    try {
      const profile = registration ? { name: $("login").value.trim(), activation_code: $("activation").value.trim(),
        phone_ip: $("phone").value.trim(), gender: $("gender").value, age: Number($("age").value),
        password_confirm: $("pw2").value } : {};
      const r = await post("/api/users/accept", { code, password: $("pw").value, ...profile });
      $("form").reset();
      $("form").hidden = true;
      $("lead").textContent = r.note || "Готово.";
      $("done").hidden = !!r.pending;
    } catch (e) { $("err").textContent = e.message; $("go").disabled = false; }
  });

  start();
})();
