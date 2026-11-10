"""Агент «Mistral Dev» вкладки «Агенты»: разработка и управление хабом из чата, без подтверждений (решение владельца, 09.11.2026).

Это тонкий адаптер. Хаб передаёт супер-администратору ctx.dev: службу прямого доступа (hub_dev.HubDev), список нейросетей
Sky по API и фабрику вызова модели. Инструменты, проверки и журнал — в hub_dev.py; те же инструменты внешний клиент Mistral
(Le Chat, Vibe) получает через MCP scope hub_dev, и его вызовы видны в этом же журнале.
"""
from code_workspace import CodeError

from . import AgentError

ACTIONS = ("state", "send", "poll", "stop", "reset")
PREFERRED = "mistral"


def pick_engine(engines):
    """Нейросеть по умолчанию: готовая карточка Mistral, иначе первая готовая."""
    ready = [e for e in engines if e.get("ready")]
    for e in ready:
        if PREFERRED in ("%s %s %s" % (e.get("id"), e.get("name"), e.get("model"))).lower():
            return e["id"]
    return ready[0]["id"] if ready else ""


def handle(action, args, ctx):
    dev = getattr(ctx, "dev", None)
    if dev is None:
        raise AgentError("Агент разработки доступен только супер-администратору", 403)
    svc = dev.service
    try:
        if action == "state":
            engines = dev.engines()
            return dict(svc.chat_state(), engines=engines, default_engine=pick_engine(engines))
        if action == "send":
            engines = dev.engines()
            engine = str(args.get("engine") or pick_engine(engines))
            found = next((e for e in engines if e["id"] == engine), None)
            if found is None:
                raise AgentError("Нейросеть не найдена: включите карточку Mistral во вкладке Sky и задайте ключ API", 409)
            if not found.get("ready"):
                raise AgentError("Нейросеть не готова: %s" % (found.get("why") or "проверьте карточку во вкладке Sky"), 409)
            return dict(svc.chat_send(args.get("prompt"), dev.llm(engine), dev.who), engine=engine)
        if action == "poll":
            return svc.chat_poll(args.get("after"))
        if action == "stop":
            return svc.chat_stop()
        if action == "reset":
            return svc.chat_reset()
    except CodeError as e:
        raise AgentError(str(e), 409) from e
    raise AgentError("Неизвестное действие агента", 400)
