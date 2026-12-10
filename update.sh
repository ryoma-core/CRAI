#!/bin/bash

set -e

cd ~/CRAI

echo "========== CRAI MASTER UPDATE =========="

git fetch origin
git reset --hard origin/master

echo "========== UPDATE COMPLETE =========="
