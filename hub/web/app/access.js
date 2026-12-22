"use strict";

const ManagedPanel = {
  async open(view) {
    const ui = TeamPanel;
    const box = ui.section(view.shell, "Доступ модели к машине");
    const form = ui.make("div");
    const records = ui.make("div");
    box.append(form, records);
    const active = () => ui.active(view) && box.isConnected;
    const api = (op, fields = {}) => CL.act("managed_access", {op, chat_id: view.cid, ...fields});
    let catalog = {};
    const reload = async () => {
      const snapshot = await api("list");
      if (!active()) return;
      catalog = snapshot.operations;
      records.replaceChildren();
      for (const grant of snapshot.grants) {
        const card = ui.make("div", undefined, "cl-sec");
        const seat = view.members.find(m => m.id === grant.seat);
        const host = snapshot.targets.find(t => t.id === grant.target);
        const effective = grant.state === "active";
        const state = {active:"Действует", expired:"Срок истёк", revoked:"Отозван",
          issuing:"Выдаётся", revoked_local:"Отозван на хабе. Узел ещё не подтвердил отзыв",
          changed:"Подключение изменилось. Требуется новая выдача"}[grant.state] || grant.state;
        card.append(ui.make("strong", (seat?.name || grant.engine) + " · " + grant.model + " → " + (host?.name || grant.target)));
        let location = grant.scope || "Вся папка обмена";
        let confirmPolicy = null;
        if (location.startsWith("area:")) {
          try {
            const chosen = JSON.parse(location.slice(5));
            location = chosen.kind === "machine" ? "Вся машина" : chosen.kind === "exchange" ? (chosen.path || "Папка обмена") : chosen.path;
            if (Array.isArray(chosen.confirm)) confirmPolicy = chosen.confirm;
          } catch (_) { location = "Некорректная область"; }
        }
        card.append(ui.make("p", state + " · " + location + " · до " + new Date(grant.expires*1000).toLocaleString()));
        card.append(ui.make("p", grant.operations.map(op => catalog[op]).join(". ")));
        if (confirmPolicy !== null) {
          card.append(ui.make("p", confirmPolicy.length
            ? "Подтверждение требуется для: " + confirmPolicy.map(op => catalog[op] || op).join("; ")
            : "Для выбранных действий подтверждение каждого вызова не требуется."));
        }
        if (effective || ["changed","revoked_local","issuing"].includes(grant.state)) {
          card.append(ui.button(grant.state === "revoked_local" ? "Доставить отзыв узлу" : "Отозвать доступ", async () => {
            const result = await api("revoke", {id:grant.id});
            if (active()) { CL.toast(result.note || "Доступ отозван"); await reload(); }
          }));
        }
        records.append(card);
      }
      if (!snapshot.grants.length) records.append(ui.make("p", "В этом чате у вашей учётной записи нет выданных разрешений."));
      if (snapshot.audit.length) {
        const log = ui.make("details");
        log.append(ui.make("summary","Журнал операций"));
        const kinds = {issue:"Выдача", revoke:"Отзыв", invalid:"Недопустимая операция",
          active:"Разрешён", dispatch:"Передано агенту", ok:"Выполнено", denied:"Отклонено", unknown:"Исход неизвестен",
          revoked:"Отозван", revoked_local:"Отозван на хабе"};
        for (const event of snapshot.audit) {
          log.append(ui.make("p", new Date(event.at*1000).toLocaleString() + " · " + event.seat + " → " + event.target
            + " · " + (kinds[event.op] || catalog[event.op] || event.op) + " · " + (kinds[event.outcome] || event.outcome)));
        }
        records.append(log);
      }
      return snapshot;
    };
    try {
      const info = await reload();
      if (!active() || !info) return;
      if (!view.members.length) {
        form.append(ui.make("p", "Добавьте исполнителя в чат, чтобы выдать ему доступ."));
        return;
      }
      const field = (label, element, name) => {
        element.name = name;
        return ui.label(form, label, element);
      };
      if (info.owner_scope === "session") {
        form.append(ui.make("p", "Вы вошли общим паролем DevAdmin. Разрешения привязаны к этому сеансу. Для подтверждения с другого устройства войдите под именной учётной записью DevAdmin."));
      }
      const seat = field("Исполнитель", ui.select(view.members.map(m=>[m.id, m.name + " · " + (m.model || m.engine)])), "managedSeat");
      const target = field("Машина", ui.select(info.targets.map(t=>[t.id,t.name])), "managedTarget");
      const profile = field("Профиль", ui.select([["partial","Выбранные операции"],["full","Все доступные операции"]]), "managedProfile");
      const area = field("Область файлов", ui.select([["exchange","Папка обмена"],["directory","Выбранная папка"],["volume","Выбранный том"],["machine","Вся машина"]]), "managedArea");
      const directory = field("Абсолютный путь на выбранной машине", ui.field("text",""), "managedDirectory");
      const volumes = ui.make("datalist");
      volumes.id = "managed-volume-list";
      directory.setAttribute("list", volumes.id);
      form.append(volumes);
      const scope = field("Подпапка обмена", ui.field("text",""), "managedScope");
      scope.placeholder = "Например, отчёты/ноябрь";
      const minutes = field("Срок в минутах", ui.field("number","60"), "managedMinutes");
      minutes.min=1; minutes.max=1440;
      const operations = ui.make("fieldset");
      operations.append(ui.make("legend","Разрешённые операции"));
      form.append(operations);
      const checks = Object.entries(catalog).map(([op, text]) => {
        const check = ui.field("checkbox");
        check.value = op; check.checked = op === "status";
        ui.label(operations, text, check);
        return check;
      });
      const customConfirm = field("Самостоятельно выбрать подтверждения", ui.field("checkbox"), "managedCustomConfirm");
      const confirmBox = ui.make("fieldset");
      confirmBox.append(ui.make("legend", "Запрашивать подтверждение для операции"));
      const confirmations = Object.entries(catalog).map(([op, text]) => {
        const check = ui.field("checkbox");
        check.checked = true;
        if (op === "owner_action") check.disabled = true;
        ui.label(confirmBox, text, check);
        return {op, check};
      });
      form.append(confirmBox);
      const selected = new Set(["status"]);
      let available = new Set();
      let supportsConfirmation = false;
      const status = ui.make("p");
      status.setAttribute("aria-live", "polite");
      form.append(status);
      const sync = () => {
        const full = profile.value === "full";
        scope.disabled = full || area.value !== "exchange";
        directory.disabled = !["directory", "volume"].includes(area.value);
        customConfirm.disabled = !supportsConfirmation;
        confirmBox.disabled = !supportsConfirmation || !customConfirm.checked;
        for (const check of checks) {
          const allowed = available.has(check.value) && (check.value !== "system_command" || area.value === "machine");
          check.disabled = full || !allowed;
          check.checked = allowed && (full || selected.has(check.value));
        }
        issue.disabled = !checks.some(c => c.checked);
      };
      profile.onchange = sync;
      area.onchange = sync;
      customConfirm.onchange = sync;
      for (const check of checks) check.onchange = () => {
        if (check.checked) selected.add(check.value); else selected.delete(check.value);
        sync();
      };
      let sequence = 0;
      const describe = async () => {
        const current = ++sequence;
        available = new Set();
        supportsConfirmation = false;
        customConfirm.checked = false;
        sync();
        status.textContent = "Проверяем возможности машины…";
        try {
          const info = await api("describe", {target: target.value});
          if (!active() || current !== sequence) return;
          available = new Set(info.operations);
          supportsConfirmation = info.confirmation_policy === true;
          volumes.replaceChildren(...(info.volumes || []).map(value => {
            const option = ui.make("option");
            option.value = value;
            return option;
          }));
          status.textContent = available.size ? "Агент " + info.agent + " разрешает операций: " + available.size
            : "Владелец машины отключил управляемые операции.";
          if (info.platform) status.textContent += " · " + info.platform + " · процесс агента "
            + (info.elevated ? "с повышенными правами" : "с обычными правами");
          sync();
        } catch (err) {
          if (active() && current === sequence) status.textContent = err.message || String(err);
        }
      };
      target.onchange = describe;
      form.append(ui.make("p", "Для папки обмена пустая подпапка означает всю BlackFoxExchange на выбранной машине. Выбранная папка должна существовать на целевой машине. "
        + "Файловые операции действуют в выбранной области и в пределах прав агента. По умолчанию чтение тома и всей машины, запись, загрузка и остановка модели требуют подтверждения. При настройке подтверждений можно изменить это для отдельных операций. Поблочные права позволяют работать с любыми форматами и закрытыми ранее путями, доступными процессу агента. Системная команда может читать, изменять и удалять любые файлы, доступные процессу агента. Для неё выберите всю машину и разрешите соответствующую операцию. "
        + "Для действия хаб сверяет точный ID модели в ответе поставщика. Клиент без такого ID сможет отвечать в чате. "
        + "Прочитанный текст или начало двоичного файла получит выбранная модель. Её ответ виден участникам чата."));
      const issue = ui.button("Выдать доступ", async () => {
        const fields = {seat:seat.value, target:target.value, profile:profile.value, scope:scope.value.trim(),
          operations:checks.filter(c=>c.checked).map(c=>c.value), minutes:Number(minutes.value)};
        fields.allow_system = checks.some(c => c.checked && c.value === "system_command") && area.value === "machine";
        fields.allow_files = checks.some(c => c.checked && ["file_read", "file_create", "file_change", "file_delete"].includes(c.value));
        if (area.value !== "exchange") {
          fields.area = {kind:area.value, path:area.value === "machine" ? "" : directory.value.trim()};
          if (!customConfirm.disabled && customConfirm.checked) {
            fields.area.confirm = confirmations.filter(item => checks.some(check => check.checked && check.value === item.op)
              && (item.check.checked || item.op === "owner_action")).map(item => item.op);
          }
        } else if (!customConfirm.disabled && customConfirm.checked) {
          fields.area = {kind:"exchange", path:scope.disabled ? "" : scope.value.trim(),
            confirm:confirmations.filter(item => checks.some(check => check.checked && check.value === item.op)
              && (item.check.checked || item.op === "owner_action")).map(item => item.op)};
        }
        if (fields.allow_files) {
          fields.area ||= {kind:"exchange", path:scope.disabled ? "" : scope.value.trim()};
          fields.area.wide = true;
        }
        const result = await api("issue", fields);
        if (active() && result.grant) { CL.toast("Агент подтвердил выдачу доступа"); await reload(); }
      });
      form.append(issue, ui.button("Обновить разрешения", async () => { await reload(); await describe(); }));
      await describe();
    } catch (err) {
      if (active()) { form.replaceChildren(ui.make("p", err.message || String(err))); }
    }
  }
};
