import copy
import io
import json
import os
from pathlib import Path
import subprocess
import textwrap
import unittest
from types import SimpleNamespace
from unittest.mock import patch

WORKFLOW = Path(__file__).resolve().parents[1] / '.github/workflows/native-automerge.yml'
SOURCE = textwrap.dedent(WORKFLOW.read_text().split("python3 - << 'PY'\n", 1)[1].rsplit('          PY', 1)[0])
REPO = 'styayur/Ergondesu'
SHA = '1' * 40


def pull():
    return {'state': 'open', 'draft': False, 'auto_merge': None,
            'base': {'ref': 'main', 'repo': {'full_name': REPO}},
            'head': {'sha': SHA, 'repo': {'full_name': REPO}},
            'user': {'id': 324560549, 'login': 'styayur'}}


class AutoMergeTests(unittest.TestCase):
    def run_policy(self, initial=None, final=None, files='crates/example.rs\n', default='main', env=None):
        views = iter([initial or pull(), final or initial or pull()])
        calls = []

        def gh(command, **kwargs):
            calls.append(command)
            if command[:3] == ['gh', 'api', f'repos/{REPO}']:
                output = json.dumps({'default_branch': default})
            elif command[:3] == ['gh', 'api', f'repos/{REPO}/pulls/7']:
                output = json.dumps(next(views))
            elif command[:3] == ['gh', 'api', '--paginate']:
                output = files
            elif command[:3] == ['gh', 'pr', 'merge']:
                output = ''
            else:
                self.fail(f'unexpected command: {command}')
            return SimpleNamespace(returncode=0, stdout=output, stderr='')

        environment = {'BASE_REPO': REPO, 'PR_NUMBER': '7', 'HEAD_SHA': SHA,
                       'AUTHOR_ID': '324560549', 'AUTHOR_LOGIN': 'styayur'}
        environment.update(env or {})
        with patch.dict(os.environ, environment, clear=True), patch.object(subprocess, 'run', gh), patch('sys.stdout', new_callable=io.StringIO):
            try:
                exec(compile(SOURCE, str(WORKFLOW), 'exec'), {})
            except SystemExit as error:
                self.assertEqual(error.code, 0)
        return calls

    def test_default_base_keeps_exact_head_and_no_bypass(self):
        calls = self.run_policy()
        self.assertEqual(calls[-1], ['gh', 'pr', 'merge', '7', '--repo', REPO, '--squash', '--auto', '--match-head-commit', SHA])
        self.assertEqual(sum(c == ['gh', 'api', f'repos/{REPO}/pulls/7'] for c in calls), 2)

    def test_new_sensitive_commit_revokes_existing_auto_merge(self):
        view = pull()
        view["auto_merge"] = {"enabled_by": "owner"}
        calls = self.run_policy(initial=view, files=".github/workflows/release.yml\n")
        self.assertEqual(calls[-1], ["gh", "pr", "merge", "7", "--repo", REPO,
                                     "--disable-auto", "--match-head-commit", SHA])

    def test_retarget_revokes_existing_request_only_for_current_head(self):
        view = pull()
        view['auto_merge'] = {'enabled_by': 'owner'}
        view['base']['ref'] = 'development'
        self.assertIn('--disable-auto', self.run_policy(initial=view)[-1])
        view['head']['sha'] = '2' * 40
        self.assertFalse(any(c[1:3] == ['pr', 'merge'] for c in self.run_policy(initial=view)))

    def test_too_many_changed_files_for_review_refuses(self):
        view = pull()
        view["changed_files"] = 3001
        self.assertFalse(any(c[1:3] == ["pr", "merge"] for c in self.run_policy(view)))

    def test_development_base_never_merges(self):
        view = pull()
        view['base']['ref'] = 'genesis/rc5-post-release'
        self.assertFalse(any(c[1:3] == ['pr', 'merge'] for c in self.run_policy(view)))

    def test_current_draft_never_merges(self):
        view = pull()
        view['draft'] = True
        self.assertFalse(any(c[1:3] == ['pr', 'merge'] for c in self.run_policy(view)))

    def test_retarget_draft_head_or_close_during_file_read_refuses(self):
        for field, value in [('base', 'development'), ('draft', True), ('head', '2' * 40), ('state', 'closed')]:
            with self.subTest(field=field):
                view = pull()
                if field == 'base':
                    view['base']['ref'] = value
                elif field == 'head':
                    view['head']['sha'] = value
                else:
                    view[field] = value
                self.assertFalse(any(c[1:3] == ['pr', 'merge'] for c in self.run_policy(final=view)))

    def test_default_branch_is_read_not_hardcoded(self):
        view = pull()
        view['base']['ref'] = 'trunk'
        self.assertTrue(any(c[1:3] == ['pr', 'merge'] for c in self.run_policy(view, default='trunk')))
        self.assertFalse(any(c[1:3] == ['pr', 'merge'] for c in self.run_policy(default='trunk')))

    def test_sensitive_current_and_previous_paths_refuse(self):
        for path in ['.github/workflows/ci.yml', '.github/actions/a', 'CODEOWNERS', '.github/dependabot.yml']:
            with self.subTest(path=path):
                self.assertFalse(any(c[1:3] == ['pr', 'merge'] for c in self.run_policy(files='safe.rs\n' + path + '\n')))

    def test_fork_unknown_author_and_already_enabled_refuse(self):
        for field in ['fork', 'author', 'auto_merge']:
            with self.subTest(field=field):
                view = pull()
                if field == 'fork':
                    view['head']['repo'] = None
                elif field == 'author':
                    view['user']['login'] = 'another-user'
                else:
                    view['auto_merge'] = {'enabled_by': 'owner'}
                self.assertFalse(any(c[1:3] == ['pr', 'merge'] for c in self.run_policy(final=view)))

    def test_dependabot_metadata_keeps_patch_minor_restriction(self):
        view = pull()
        view['user'] = {'id': 49699333, 'login': 'dependabot[bot]'}
        for kind in ['', 'version-update:semver-major', 'version-update:semver-patch', 'version-update:semver-minor']:
            with self.subTest(kind=kind):
                calls = self.run_policy(view, env={'AUTHOR_ID': '49699333', 'AUTHOR_LOGIN': 'dependabot[bot]', 'UPDATE_TYPE': kind})
                self.assertEqual(any(c[1:3] == ['pr', 'merge'] for c in calls), kind.endswith(('patch', 'minor')))

    def test_job_gate_requires_event_default_base(self):
        self.assertIn('github.event.pull_request.base.ref == github.event.repository.default_branch', WORKFLOW.read_text())


if __name__ == '__main__':
    unittest.main()
