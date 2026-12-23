// Push constants comuns a todos os shaders (64 bytes; espelha `Pc` em interp.rs).
layout(push_constant) uniform PC {
    ivec2 out_size; // tamanho da imagem escrita
    ivec2 in_size;  // tamanho da entrada principal (ou do nível grosso)
    vec4 f;         // parâmetros float (depende do shader)
    ivec4 i;        // parâmetros int (depende do shader)
    ivec4 j;        // mais parâmetros int (profundidade: j.x ligada, j.y invertida)
} pc;
