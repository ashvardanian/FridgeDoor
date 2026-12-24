import { followArrowKeys } from "./remote";

interface Photo {
    key: string;
    /** When it was taken, in seconds since 1970. */
    captured: number;
}

const element = <Kind extends HTMLElement>(id: string) => document.getElementById(id) as Kind;
const search = element<HTMLInputElement>("search");
const message = element<HTMLParagraphElement>("message");
const photos = element<HTMLElement>("photos");
const viewer = element<HTMLDialogElement>("viewer");
const photo = element<HTMLImageElement>("photo");

let latest = new AbortController();

async function show(phrase: string) {
    latest.abort();
    const { signal } = (latest = new AbortController());
    const route = phrase ? `/api/search?text=${encodeURIComponent(phrase)}` : "/api/timeline";
    try {
        const response = await fetch(route, { signal });
        if (!response.ok) throw new Error(`the server answered ${response.status}`);
        const found: Photo[] = await response.json();
        photos.replaceChildren(...found.map(tile));
        message.textContent = found.length ? "" : phrase ? `No photos match “${phrase}”.` : "No photos yet.";
    } catch (error) {
        if (signal.aborted) return;
        photos.replaceChildren();
        message.textContent = `Can't load photos: ${(error as Error).message}.`;
    }
}

function tile({ key, captured }: Photo) {
    const day = new Date(captured * 1000).toLocaleDateString(undefined, { dateStyle: "long" });
    const button = document.createElement("button");
    const image = document.createElement("img");
    image.src = `/media/${key}/grid`;
    image.alt = `Photo from ${day}`;
    image.loading = "lazy";
    button.append(image);
    button.onclick = () => {
        photo.src = `/media/${key}/screen`;
        photo.alt = image.alt;
        viewer.showModal();
    };
    return button;
}

let typing = 0;
search.oninput = () => {
    clearTimeout(typing);
    typing = window.setTimeout(() => show(search.value.trim()), 200);
};
viewer.onclick = () => viewer.close();
followArrowKeys(search, photos, viewer);
show("");
