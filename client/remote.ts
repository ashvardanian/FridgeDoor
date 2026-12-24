/** Moves between the search box and the photo grid with the arrow keys of a TV remote. */
export function followArrowKeys(search: HTMLElement, grid: HTMLElement, viewer: HTMLDialogElement) {
    addEventListener("keydown", (event) => {
        if (viewer.open || !event.key.startsWith("Arrow")) return;
        const tiles = Array.from(grid.children) as HTMLElement[];
        const current = tiles.indexOf(document.activeElement as HTMLElement);
        if (current < 0) {
            if (event.key !== "ArrowDown") return;
            tiles[0]?.focus();
        } else {
            const columns = getComputedStyle(grid).gridTemplateColumns.split(" ").length;
            const step = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -columns, ArrowDown: columns }[event.key] ?? 0;
            (current + step < 0 ? search : tiles[Math.min(current + step, tiles.length - 1)]).focus();
        }
        event.preventDefault();
    });
}
