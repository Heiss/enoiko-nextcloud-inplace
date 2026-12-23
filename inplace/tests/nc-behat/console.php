<?php
// What the suites call as `occ`. Nothing is mapped: a scenario that needs a
// command of Nextcloud's fails there and says which.
fwrite(STDERR, 'no occ here: ' . implode(' ', array_slice($argv, 1)) . "\n");
exit(1);
