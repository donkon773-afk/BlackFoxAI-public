"""BlackFox Arma bridge v2. Fixed local channel, bounded data-only commands and ACKs.
The hub remains unchanged: commands.jsonl -> SQF array -> engine -> state.json.
"""
import hashlib, json, math, os, re, time
from pathlib import Path
ROOT = Path(os.environ.get('BF_ARMA_ROOT', Path(__file__).resolve().parent.parent))
ARMA_DIR = ROOT / 'data' / 'arma3'
CHANNEL = os.environ.get('BF_ARMA_CHANNEL', 'live')
if CHANNEL not in ('live', 'qa'): raise ValueError('Invalid bridge channel')
TRANSPORT = Path(os.environ.get('USERPROFILE', str(Path.home()))) / '.blackfox' / 'arma-bridge' / CHANNEL  # same fixed folder as BFBridge_x64.dll
COMMANDS_PATH = ARMA_DIR / 'commands.jsonl'
STATE_PATH = ARMA_DIR / 'state.json'
CURSOR_PATH = ARMA_DIR / ('relay-v2-' + CHANNEL + '.json')

def atomic(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + '.relay.tmp')
    tmp.write_text(value, encoding='utf-8'); os.replace(tmp, path)

def parse_sqf(raw):
    """Parse only arrays, doubled-quote strings, booleans, finite numbers. Never eval."""
    tokens = re.findall(r'\s*("(?:[^"\x00-\x1f]|"")*"|true\b|false\b|-?\d+(?:\.\d*)?(?:[eE][+-]?\d+)?|[\[\],]|\S)', raw)
    i = 0
    def value(depth=0):
        nonlocal i
        if depth > 12 or i >= len(tokens): raise ValueError('Invalid array')
        t=tokens[i];i+=1
        if t=='[':
            out=[]
            if i<len(tokens) and tokens[i]==']':i+=1;return out
            while True:
                out.append(value(depth+1))
                if i>=len(tokens):raise ValueError('Unclosed array')
                sep=tokens[i];i+=1
                if sep==']':return out
                if sep!=',':raise ValueError('Invalid separator')
        if t.startswith('"') and t.endswith('"'):return t[1:-1].replace('""','"')
        if t in ('true','false'):return t=='true'
        n=float(t)
        if not math.isfinite(n):raise ValueError('Non-finite')
        return n
    result=value()
    if i!=len(tokens):raise ValueError('Trailing input')
    return result

def sqf(value):
    if isinstance(value,str):return '"'+value.replace('"','""')+'"'
    if isinstance(value,list):return '['+','.join(sqf(x) for x in value)+']'
    if isinstance(value,bool):return str(value).lower()
    if isinstance(value,(int,float)) and math.isfinite(value):return str(value)
    raise ValueError('Unsupported data')

RADIO_KINDS={'support':('mortar','artillery','mlrs','bombs','rockets'),
             'squad':('follow','hold','move','fire','holdfire','attack','prone','crouch','stand','auto','getin','getout'),
             'ally':('move','attack','hold')}

def command(c, groups, targets):
    if not isinstance(c,dict):return None
    action=c.get('action');group=c.get('group','');arg=''
    if action=='message':arg=str(c.get('text',''))[:500];group='hq' if c.get('channel')=='hq' else 'enemy'
    elif action=='radio':
        # an action the HQ dispatcher took for a player's radio call; the game re-checks every rule itself
        do=c.get('do');kind=c.get('kind');pos=c.get('pos');call=c.get('call')
        if do not in RADIO_KINDS or kind not in RADIO_KINDS[do] or type(call) is not int:return None
        if not isinstance(pos,list) or len(pos)!=2 or not all(type(v) in (int,float) and math.isfinite(v) and v>=0 for v in pos):return None
        group=str(call);arg=[do,kind,round(pos[0]),round(pos[1])]
    elif group not in groups:return None
    elif action in ('move','waypoint','patrol'):
        arg=c.get('pos')
        if not isinstance(arg,list) or len(arg)!=3 or not all(type(v) in (int,float) and math.isfinite(v) for v in arg):return None
    elif action=='attack':
        arg=c.get('target')
        if arg not in targets:return None
    elif action=='hold':pass
    elif action=='stance':
        arg=c.get('stance')
        if arg not in ('up','middle','down','auto'):return None
    elif action=='formation':
        arg=c.get('formation')
        if arg not in ('column','line','wedge','echleft','echright','vee','diamond','file'):return None
    else:return None
    return [action,group,arg]

class Relay:
    def __init__(self):
        try:self.cursor=json.loads(CURSOR_PATH.read_text('utf-8'))
        except (OSError,ValueError):self.cursor={'offset':0,'session':'','pending':[]}
        self.last_state=None
    def step(self):
        path=TRANSPORT/'state.sqfdata'
        if not path.exists() or time.time()-path.stat().st_mtime>15:return False
        raw=path.read_text('utf-8');state=parse_sqf(raw)
        if len(state)<9 or state[0]!=2:raise ValueError('Unsupported state schema')
        _,session,world,sim,side,rows,contacts,events,acks=state[:9]
        radio=state[9] if len(state)>9 and isinstance(state[9],list) else []
        world_size=state[10] if len(state)>10 else 0
        if not isinstance(session,str) or not re.fullmatch(r'[0-9_eE.+-]+',session):raise ValueError('Invalid session')
        if self.cursor['session']!=session:
            self.cursor.update(session=session,pending=[],since=time.time()-15)
        now=time.time();acked={a[0] for a in acks}
        pending=[p for p in self.cursor['pending'] if p['id'] not in acked and now-p['at']<30]
        groups={r[0] for r in rows};targets={r[0] for r in contacts}
        if COMMANDS_PATH.exists():
            size=COMMANDS_PATH.stat().st_size
            offset=self.cursor['offset']
            if size<offset:offset=0
            with COMMANDS_PATH.open('rb') as f:
                f.seek(offset)
                # Never unlink the hub's append file; a partial trailing line waits for next tick.
                while len(pending)<16:
                    line=f.readline(16385)
                    if not line or not line.endswith(b'\n'):break
                    start=offset;offset=f.tell()
                    try:
                        c=json.loads(line);ts=c.get('ts',0)
                        if not isinstance(ts,(int,float)) or not 0<=now-ts<30 or ts<self.cursor.get('since',0):continue
                        row=command(c,groups,targets)
                        if row is None:continue
                        cid=hashlib.sha256((session+str(start)).encode()+line).hexdigest()[:24]
                        if cid not in acked:pending.append({'id':cid,'row':row,'at':now})
                    except (ValueError,TypeError):continue
            self.cursor['offset']=offset
        self.cursor['pending']=pending
        packet=[session,[[p['id']]+p['row'] for p in pending]]
        wire=sqf(packet)
        if len(wire.encode('utf-8'))>7000:raise ValueError('Command frame oversized')
        atomic(CURSOR_PATH,json.dumps(self.cursor))
        atomic(TRANSPORT/'commands.sqfdata',wire)
        if self.last_state!=raw:
            hub={'updated':now,'session':session,'world':world,'simulation_time':sim,'side':side,
                 'units':[dict(zip(('group','pos','behaviour','combat','count','vehicle'),r)) for r in rows],
                 'players':[{'id':r[0],'name':r[0],'pos':r[1],'vehicle':r[2]} for r in contacts],
                 'contacts':[{'id':r[0],'pos':[round(v) for v in r[1]],'type':r[2]} for r in contacts],'scenario_started':True,'world_size':world_size,
                 'radio':[dict(zip(('id','text','pos','grid','vehicle','sitrep','known','time','dir','squad'),r)) for r in radio if isinstance(r,list)],
                 'events':events,'acks':[{'id':a[0],'ok':a[1]} for a in acks],
                 'notes':'ACW bridge v2: known contacts only; groups use G_* IDs; target IDs T_*. Spawn is disabled. Orders have an 8 second lease.'}
            atomic(STATE_PATH,json.dumps(hub,ensure_ascii=False));self.last_state=raw
        return True

def main():
    TRANSPORT.mkdir(parents=True,exist_ok=True);ARMA_DIR.mkdir(parents=True,exist_ok=True)
    # One consumer per channel; OS releases the lock if this process exits.
    import msvcrt
    lock=(TRANSPORT/'relay.lock').open('a+b');lock.seek(0);lock.write(b'0');lock.flush();lock.seek(0)
    try:msvcrt.locking(lock.fileno(),msvcrt.LK_NBLCK,1)
    except OSError:print('relay v2 already running',flush=True);raise SystemExit(3)
    relay=Relay();print('BlackFox Arma transport v2 channel='+CHANNEL,flush=True)
    while True:
        try:relay.step()
        except (OSError,ValueError,TypeError,IndexError,KeyError) as error:print('relay: '+type(error).__name__,flush=True)
        time.sleep(1)
if __name__=='__main__':main()
