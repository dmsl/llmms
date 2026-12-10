#!/bin/sh
# Gives every page's local scripts and styles a new ?v= number (month, day, hour, minute),
# so browsers fetch the changed files. Run it after changing a .js or .css file.
#     sh scripts/bump-version.sh
cd "$(dirname "$0")/../desktop/frontend" || exit 1
V=$(date +%m%d%H%M)
perl -pi -e 's{(\.(?:js|css))\?v=\w+"}{$1?v='$V'"}g' index.html html/*.html p2p/*.html
echo "version $V"
