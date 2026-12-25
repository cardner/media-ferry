"""Tests of what the Last.fm scripts share. Nothing is sent.

    python3 -m unittest discover -s tests
"""

import contextlib
import io
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock
from urllib import parse

import lastfm_common as lastfm

CONFIG = lastfm.LastfmConfig("key", "secret", "", "session")
SESSION = b"<lfm status='ok'><session><name>Ann</name><key>k1</key></session></lfm>"


@contextlib.contextmanager
def answering(*answers):
    """Last.fm gives these answers. Yields the fields of each request."""
    sent = []

    def urlopen(req, timeout):
        sent.append(dict(parse.parse_qsl(req.data.decode("utf-8"))))
        return io.BytesIO(answers[len(sent) - 1])

    with mock.patch.object(lastfm.request, "urlopen", urlopen):
        yield sent


def scrobbled(accepted, ignored):
    counts = f"accepted='{accepted}' ignored='{ignored}'"
    return f"<lfm status='ok'><scrobbles {counts}/></lfm>".encode()


class Signing(unittest.TestCase):
    def test_names_and_values_in_order_of_name_then_the_secret(self):
        # MD5 of "api_keyxmethodauth.getSessiontokenymysecret"
        params = {"token": "y", "method": "auth.getSession", "api_key": "x"}
        self.assertEqual(
            lastfm.build_lastfm_api_sig(params, "mysecret"),
            "ef43c61bc2f2c512febafd45c4f2579f",
        )

    def test_other_alphabets_are_signed_as_utf8(self):
        # MD5 of "artistKučkasecret"
        self.assertEqual(
            lastfm.build_lastfm_api_sig({"artist": "Kučka"}, "secret"),
            "f02ec85be8e5c4626fac1285e087ade5",
        )


class EnvFile(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / ".env"
        environ = mock.patch.dict(os.environ, {"SET": "before"}, clear=True)
        environ.start()
        self.addCleanup(environ.stop)

    def test_reads_values_and_leaves_what_is_set(self):
        self.path.write_text(
            "# a note\n\nno equals sign\nSET=file\nA = \"one two\"\nB='x=y'\n",
            encoding="utf-8",
        )
        lastfm.load_local_env(str(self.path))
        self.assertEqual(dict(os.environ), {"SET": "before", "A": "one two", "B": "x=y"})

    def test_no_file_is_no_values(self):
        lastfm.load_local_env(str(self.path))
        self.assertEqual(dict(os.environ), {"SET": "before"})

    def test_saving_changes_one_line(self):
        self.path.write_text("# a note\nKEY_2=b\nKEY = a\n", encoding="utf-8")
        lastfm.save_env_value("KEY", "new", str(self.path))
        lastfm.save_env_value("MORE", "ü", str(self.path))
        self.assertEqual(
            self.path.read_text(encoding="utf-8"),
            '# a note\nKEY_2=b\nKEY="new"\nMORE="ü"\n',
        )
        self.assertEqual(os.environ["KEY"], "new")

    def test_what_is_saved_is_read_again(self):
        lastfm.save_env_value("LASTFM_SESSION_KEY", "k1", str(self.path))
        del os.environ["LASTFM_SESSION_KEY"]
        lastfm.load_local_env(str(self.path))
        self.assertEqual(lastfm.read_config().session_key, "k1")


class Requests(unittest.TestCase):
    def test_a_session_is_the_name_and_the_key(self):
        with answering(SESSION) as sent:
            session = lastfm.fetch_lastfm_session(CONFIG, "ann", "pass word")
        self.assertEqual(session, ("Ann", "k1"))
        signature = sent[0].pop("api_sig")
        self.assertEqual(sent[0]["password"], "pass word")
        self.assertEqual(signature, lastfm.build_lastfm_api_sig(sent[0], "secret"))

    def test_an_answer_without_a_key_is_an_error(self):
        with answering(b"<lfm status='ok'><session/></lfm>"):
            with self.assertRaisesRegex(RuntimeError, "usable session key"):
                lastfm.fetch_lastfm_session(CONFIG, "ann", "pass")

    def test_an_error_of_lastfm_is_raised(self):
        refused = b"<lfm status='failed'><error code='9'> Invalid session </error></lfm>"
        with answering(refused):
            with self.assertRaisesRegex(RuntimeError, "^Last.fm error 9: Invalid session$"):
                lastfm.submit_batch([lastfm.Play("A", "T", 1)], CONFIG)

    def test_plays_go_fifty_at_a_time(self):
        plays = [lastfm.Play("Kučka", f"T{n}", 1000 + n, n) for n in range(51)]
        said = io.StringIO()
        with answering(scrobbled(49, 1), scrobbled(1, 0)) as sent:
            with contextlib.redirect_stdout(said):
                lastfm.upload_plays(plays, CONFIG)
        first, second = sent
        self.assertEqual(sum(name.startswith("track[") for name in first), 50)
        self.assertEqual((first["artist[0]"], first["timestamp[49]"]), ("Kučka", "1049"))
        # a length that is not known is left out
        self.assertNotIn("duration[0]", first)
        self.assertEqual((second["track[0]"], second["duration[0]"]), ("T50", "50"))
        self.assertIn("Done. Accepted 50, ignored 1.", said.getvalue())

    def test_nothing_is_sent_without_a_session(self):
        config = lastfm.LastfmConfig("key", "", "", "")
        with answering() as sent:
            with self.assertRaisesRegex(
                RuntimeError, "Missing LASTFM_API_SECRET, LASTFM_SESSION_KEY"
            ):
                lastfm.upload_plays([lastfm.Play("A", "T", 1)], config)
        self.assertEqual(sent, [])


if __name__ == "__main__":
    unittest.main()
