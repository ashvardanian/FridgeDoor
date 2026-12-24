import { followArrowKeys } from "./remote";

interface Photo {
    key: string;
    /** When it was taken by the camera's own clock, in seconds since 1970. */
    captured: number;
}

const element = <Kind extends HTMLElement>(id: string) => document.getElementById(id) as Kind;
const search = element<HTMLInputElement>("search");
const message = element<HTMLParagraphElement>("message");
const photos = element<HTMLElement>("photos");
const viewer = element<HTMLDialogElement>("viewer");
const photo = element<HTMLImageElement>("photo");
const similar = element<HTMLButtonElement>("similar");

const timeline = "/api/timeline";
let latest = new AbortController();

/** Replaces the grid with the photos a route answers, or tells why it has none. */
async function show(route: string, nothing: string) {
    latest.abort();
    const { signal } = (latest = new AbortController());
    try {
        const response = await fetch(route, { signal });
        if (!response.ok) throw new Error(`the server answered ${response.status}`);
        const found: Photo[] = await response.json();
        photos.replaceChildren(...found.map(tile));
        if (route === timeline) awaitOlder(found, signal);
        message.textContent = found.length ? "" : nothing;
    } catch (error) {
        if (signal.aborted) return;
        photos.replaceChildren();
        message.textContent = `Can't load photos: ${(error as Error).message}.`;
    }
}

/** Adds the next page of the timeline once the end of this one comes near. */
function awaitOlder(page: Photo[], signal: AbortSignal) {
    const oldest = page[page.length - 1];
    if (!oldest) return;
    const observer = new IntersectionObserver(async ([entry]) => {
        if (!entry.isIntersecting) return;
        observer.disconnect();
        try {
            const response = await fetch(`/api/timeline?before=${oldest.captured}.${oldest.key}`, { signal });
            if (!response.ok) throw new Error(`the server answered ${response.status}`);
            const older: Photo[] = await response.json();
            photos.append(...older.map(tile));
            awaitOlder(older, signal);
        } catch (error) {
            if (!signal.aborted) message.textContent = `Can't load older photos: ${(error as Error).message}.`;
        }
    }, { rootMargin: "100%" });
    observer.observe(photos.lastElementChild!);
    signal.addEventListener("abort", () => observer.disconnect());
}

function tile({ key, captured }: Photo) {
    const day = new Date(captured * 1000).toLocaleDateString(undefined, { dateStyle: "long", timeZone: "UTC" });
    const button = document.createElement("button");
    const image = document.createElement("img");
    image.src = `/media/${key}/grid`;
    image.alt = `Photo from ${day}`;
    image.loading = "lazy";
    button.append(image);
    button.onclick = () => {
        photo.src = `/media/${key}/screen`;
        photo.alt = image.alt;
        similar.onclick = () => {
            search.value = "";
            show(`/api/similar/${key}`, "No similar photos.");
        };
        viewer.showModal();
    };
    return button;
}

function find(phrase: string) {
    if (!phrase) return show(timeline, "No photos yet.");
    return show(`/api/search?text=${encodeURIComponent(phrase)}`, `No photos match “${phrase}”.`);
}

let typing = 0;
search.oninput = () => {
    clearTimeout(typing);
    typing = window.setTimeout(() => find(search.value.trim()), 200);
};
viewer.onclick = () => viewer.close();
followArrowKeys(search, photos, viewer);
find("");
