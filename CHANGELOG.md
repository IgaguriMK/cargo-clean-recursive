
Version 1.2.0
------------------------------------

New Features:

* Add command's concurrency limit (`--jobs N` / `-j N`) (#17)

Fixes:

* Fixed an issue where the "Too many open files" error occurred when many projects were present. (#17)

Version 1.1.0
------------------------------------

New Features:

* Add verbose mode (`-v` or `--verbose`)

Version 1.0.0
------------------------------------

New Features:

* Add dry-run mode.
* The "Permission Denied" error is no longer displayed by default.

Fixes:

* Added missing `-r` flag. (shorter version of `--release`)


Version 0.9.7
------------------------------------

New Features:

* Add Printing for the Total Amount of Space Saved
    - Contributed by Ben Przybyszewski <przybyszewski.benjamin@gmail.com>


Verson 0.9.6
------------------------------------

Fixes:

* Correct typo in main.rs that shown as command-line help.
    - Fixed by Benjamin Loison <12752145+Benjamin-Loison@users.noreply.github.com>
