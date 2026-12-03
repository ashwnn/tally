import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { fileURLToPath, URL } from "node:url";
import { defineConfig } from "vite";

export default defineConfig({
    base: "./",
    plugins: [react(), tailwindcss()],
    build: {
        rolldownOptions: {
            input: {
                home: fileURLToPath(new URL("./index.html", import.meta.url)),
                docs: fileURLToPath(new URL("./docs.html", import.meta.url)),
            },
        },
    },
    resolve: {
        alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
    },
});
