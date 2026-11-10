"""Explicit offline export/import of all NeuroLaB branches; no source writes or agent launches."""
import argparse
import copy
import hashlib
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from hub_work import WorkStore


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='operation', required=True)
    export = sub.add_parser('export')
    export.add_argument('--source', type=Path, required=True)
    export.add_argument('--output', type=Path, required=True)
    imp = sub.add_parser('import')
    imp.add_argument('--input', type=Path, required=True)
    imp.add_argument('--database', type=Path, required=True)
    imp.add_argument('--owner', required=True)
    imp.add_argument('--apply', action='store_true')
    args = parser.parse_args()
    if args.operation == 'export':
        if args.output.exists():
            parser.error('Output exists; choose a new snapshot path')
        sys.path.insert(0, str(args.source.resolve()))
        import nlab
        local = nlab.Local('codex')
        # Existing Board.read takes the platform lock and synchronizes its store.
        # CLI has no run-history export. Read it under the same file lock, without constructing
        # the mutable Runs service (its constructor marks active runs lost and saves them).
        def snapshot():
            path = local.b.s.dir / 'runs.json'
            return {'schema': 1, 'source': 'NeuroLaB',
                'branches': copy.deepcopy(local.b.s.board['branches']), 'tasks': copy.deepcopy(local.b.s.board['tasks']),
                'runs': json.loads(path.read_text(encoding='utf-8')) if path.exists() else []}
        payload = local.read(snapshot)
        raw = json.dumps(payload, ensure_ascii=False, indent=2).encode()
        args.output.parent.mkdir(parents=True, exist_ok=True)
        with args.output.open('xb') as f:
            f.write(raw)
        print(json.dumps({'snapshot': str(args.output), 'sha256': hashlib.sha256(raw).hexdigest(),
            'branches': len(payload['branches']), 'tasks': len(payload['tasks']), 'runs': len(payload['runs'])}))
    else:
        payload = json.loads(args.input.read_text(encoding='utf-8'))
        result = WorkStore(args.database).import_neurolab(args.owner, payload, dry_run=not args.apply)
        print(json.dumps(result))


if __name__ == '__main__':
    main()
