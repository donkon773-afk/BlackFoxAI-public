"""Release checks for served language assets and physically redacted public atlases."""
import json
from pathlib import Path

ROOT=Path(__file__).resolve().parents[1]

def catalog(path):
    return json.loads(path.read_text(encoding='utf-8').split('globalThis.BlackFoxEnglish = ',1)[1].rstrip(';\n'))

def test_offline_catalogs_and_runtime_are_served(hub):
    for path in ('/i18n.js','/i18n-en.js','/atlas/cluster/js/i18n.js','/atlas/cluster/js/i18n-en.js'):
        status,body=hub['anon'].call(path,raw=True)
        assert status==200 and len(body)>100
    source=(ROOT/'web/index.html').read_text(encoding='utf-8')
    assert source.index('src="/i18n-en.js')<source.index('src="/i18n.js')

def test_catalogs_have_shared_terms_and_no_runtime_cloud_translation():
    runtime=(ROOT/'web/i18n.js').read_text(encoding='utf-8')
    assert 'fetch(' not in runtime and 'XMLHttpRequest' not in runtime
    assert 'node.nodeValue' in runtime and 'option.setAttribute' in runtime
    assert '.md,.thread-title,.tool-cmd' in runtime
    for path in [ROOT/'web/i18n-en.js',*(ROOT/'web/atlas'/aid/'js/i18n-en.js' for aid in ('neural','cluster','typesafe'))]:
        data=catalog(path)
        assert data['Войти']=='Sign in'
        assert data['[Данные Удалены]SCP']=='[DATA EXPUNGED]SCP'
        assert len(data)>1000

def test_public_chapters_are_removed_from_source_and_dictionary():
    # Private edition deliberately retains its full chapters.
    if not (ROOT/'docs/SYSTEM_SECURITY.md').exists(): return
    for base in (ROOT/'atlas/cluster',ROOT/'web/atlas/cluster'):
        html=(base/'index.html').read_text(encoding='utf-8')
        assert '[Данные Удалены]SCP' in html
        assert 'nameConstraints' not in html and 'ROUTE_POLICY' not in html
        for name in ('shield.js','roles.js','gates.js','mcp.js'):
            code=(base/'js'/name).read_text(encoding='utf-8')
            assert len(code)<150
        data=(base/'js/i18n-en.js').read_text(encoding='utf-8')
        assert 'ROUTE_POLICY' not in data and 'nameConstraints' not in data
