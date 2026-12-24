# Testing a beta

For people who try NexQL Desktop before a release. You need no knowledge of the
code. An hour is enough, and a part of the list helps too.

**Use a test database, not a real one.** `docker run --rm -d -p 5432:5432 -e
POSTGRES_HOST_AUTH_METHOD=trust postgres:18` starts an empty one. If you have
data in NexQL already, close it and copy `~/.config/nexql` and
`~/.local/share/nexql` somewhere first.

## Get it

Download the file for your system from the pre-release on the
[releases page](https://github.com/NexQL-OSS/desktop/releases). If you use NexQL
already, choose **Beta** under Settings › Updates and update in the app: that is
one of the things to test.

## Try these

1. Install it and open it. Did your system warn you? What did it say?
2. Add a connection and open it. If you can, one with SSH or a certificate.
3. Write a few queries. Use completion, a notebook and EXPLAIN.
4. Open a table, switch to WRITE, change some cells and commit. Look at the
   table in another program: is it what you meant?
5. Try to break something: `DELETE` without `WHERE`, a dry run, closing the
   window with uncommitted changes, pulling the network cable during a query.
6. Close NexQL and open it again. Is everything where you left it?
7. Work with it for a day in place of the program you use now. What did you
   go back for?

If you use a screen reader, no mouse, or a high contrast theme, section ACCESS
in [qa-matrix.md](qa-matrix.md#access-screen-reader-and-keyboard) is the most
useful thing you can do.

## Tell us

Open an [issue](https://github.com/NexQL-OSS/desktop/issues/new) for each
problem: what you did, what happened, what you expected. Add the file that
`nexql-desktop --diagnostics-bundle` writes; it holds no passwords and no SQL.
Remove names and data you do not want to share from screenshots.

**Say it first if** data was changed or lost that you did not mean to change, a
result was wrong, or NexQL closed by itself. The release waits for these.

## For the maintainer

- One round is one beta (`0.3.0-beta.1`, tagged and signed like a release and
  marked as a pre-release) with at least one tester on each of Linux, macOS and
  Windows who did not work on NexQL.
- Label reports `crash`, `data loss` or `wrong result` where they are one.
- 0.3.0 can go out when none of those three is open, each fix was tried by the
  person who reported it, and the last beta was reached through an in-app
  update on every platform. After a fix for one of the three, make another beta.
- Write down who tested what, on which system, in the release's sign-off table.
