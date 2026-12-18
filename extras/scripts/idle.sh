#!/bin/sh
# Locks the screen before the machine sleeps. swayidle runs the command through
# sh -c, and the inner quotes keep a home folder with a space in one piece.
exec swayidle -w before-sleep '"$HOME/.config/driftwm/scripts/lock.sh"'
