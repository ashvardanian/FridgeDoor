/**
 *  @file client/client.ts
 *  @author Ash Vardanian
 *  @date December 25, 2026
 *  @brief Opens the page that the address asks for, and wires up the header all pages share.
 *
 *  Each page is a function that fills its own elements, and empties them when its signal aborts.
 *  Styles show the parts of the page named on the body and hide the rest.
 */

import { openLibrary } from "./library";
import { type Address, followAddress, followRemote, goTo } from "./navigation";
import { element, openPhoto } from "./photos";
import { type Readings, openQuestion } from "./question";

const message = element("message");
const search = element<HTMLInputElement>("search");
const readings: Readings = new Map();

function openPage(address: Address, signal: AbortSignal): Promise<void> {
    switch (address.page) {
        case "library": return openLibrary(signal);
        case "question": return openQuestion(address, readings, signal);
        case "photo": return openPhoto(address.key, signal);
    }
}

element("question").onsubmit = (event) => {
    event.preventDefault();
    const question = search.value.trim();
    goTo(question ? { page: "question", question } : { page: "library" });
    search.blur();
};
element("words").onclick = () => setTimeout(() => search.focus());

const goBack = followAddress(async (address, signal) => {
    document.body.dataset.page = address.page;
    search.value = address.page === "question" ? address.question : "";
    element("title").textContent = address.page === "question" ? "Search" : "Image search";
    message.textContent = "";
    try {
        await openPage(address, signal);
    } catch (error) {
        if (!signal.aborted) message.textContent = `Can't load photos: ${(error as Error).message}.`;
    }
});
element("back").onclick = goBack;
element("close").onclick = goBack;
followRemote(goBack);
