srpm:
	@if [ "$$(id -u)" -eq 0 ]; then dnf -y install rpmdevtools tar gzip; fi
	@NAME="$$(rpmspec -q --srpm --qf '%{name}' "$(spec)")"; \
	VER="$$(rpmspec -q --srpm --qf '%{version}' "$(spec)")"; \
	WORKDIR="$$(mktemp -d)"; \
	trap 'rm -rf "$$WORKDIR"' EXIT; \
	tar --exclude=target --exclude=.git --exclude='*.rpm' --exclude='*.tar.gz' \
		--transform "s|^\.|$$NAME-$$VER|" \
		-czf "$$WORKDIR/$$NAME-$$VER.tar.gz" .; \
	rpmbuild -D "_srcrpmdir $(outdir)" -D "_sourcedir $$WORKDIR" -bs "$(spec)"
